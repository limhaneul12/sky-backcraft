import { memo, useState } from 'react';
import type { McpDesktopClient } from '@/lib/api';
import type {
  AutomationCapabilities,
  AutomationExternalAccountFlowProjection,
  AutomationOrderView,
  AutomationSessionView,
  DecisionAnalysisDecisionDetail,
  LiveOpsBundleResponse,
  RealtimeStatus,
} from '@/lib/contracts';
import type { AckOffer } from '@/lib/liveops/accountFlowAck';
import type { ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import { deriveReleaseOffer } from '@/lib/liveops/operatorCommands';
import type { PositionManagement } from '@/lib/liveops/positionManagement';
import type { ProtectionView } from '@/lib/liveops/protection';
import type { GateModel } from '@/lib/liveops/readiness';
import type { SessionStatusViewModel } from '@/lib/liveops/roster';
import type { ConditionRowModel } from '@/lib/liveops/trace';
import type { ControlAction } from '@/lib/liveops/tradingControl';
import type { EvidenceRecord } from '@/state/workbench';
import { MarketOrderbookAndTradesPanel } from '@/components/MarketOrderbookAndTradesPanel';
import { EvidenceLine } from '@/components/ui/EvidenceLine';
import { QueryState, type QueryStateStatus } from '@/components/ui/QueryState';
import { AccountFlowAckEntry } from './AccountFlowAcknowledge';
import type { BlotterTabId } from './BlotterTabs';
import { DecisionDetail, type DecisionFlow } from './DecisionDetail';
import { PositionManagementBanner } from './PositionManagementBanner';
import { PositionProtectionCard } from './PositionProtectionCard';
import { PositionReleaseEntry } from './PositionRelease';
import { ReadinessGate } from './ReadinessGate';
import { SessionHeader } from './SessionHeader';
import { TradingControlBlock, type TradingControlRead } from './TradingControlBlock';
import { LiveBlotterTabsSection } from './LiveBlotterTabsSection';
import {
  activeWindowFields,
  deriveShortfallSessions,
  type AckTarget,
} from './liveWorkspaceHelpers';

interface LiveSessionSupervisionPaneProps {
  client: McpDesktopClient;
  bundle: LiveOpsBundleResponse;
  bundleStatus: QueryStateStatus;
  bundleLoading: boolean;
  bundleFetching: boolean;
  bundleError: boolean;
  bundleErrorObj: unknown;
  bundleDataUpdatedAt: number;
  onRetryBundle: () => void;
  activeSession: AutomationSessionView;
  activeStrategyName: string | null;
  activeStatusView: SessionStatusViewModel;
  allowedLifecycle: { pause: boolean; resume: boolean; stop: boolean };
  busy: boolean;
  onLifecycle: (action: 'pause' | 'resume' | 'stop') => void;
  onInspectSession: () => void;
  controlFreshness: ControlFreshnessView;
  positionManagement: PositionManagement | null;
  protection: ProtectionView | null;
  balanceMasked: boolean;
  gateModel: GateModel;
  controlRead: TradingControlRead;
  onOpenControlDialog: (action: ControlAction) => void;
  accountFlow: AutomationExternalAccountFlowProjection | null;
  ackOffer: AckOffer;
  onOpenAckDialog: (target: AckTarget) => void;
  onSelectSession: (sessionId: string) => void;
  decisionDetail: DecisionAnalysisDecisionDetail | null;
  conditionRows: ConditionRowModel[];
  policyUnavailable: boolean;
  recentFlow: DecisionFlow | null;
  activeTab: BlotterTabId;
  onTabChange: (tab: BlotterTabId) => void;
  effectiveIntentId: string | null;
  onSelectDecision: (intentId: string) => void;
  effectiveKstDate: string;
  onKstDateChange: (next: string | null) => void;
  capabilities: AutomationCapabilities | null;
  realtimeStatus: RealtimeStatus | null;
  onCancelOwnedOrder: (clientIdentifier: string) => void;
  onInspectOwnedOrder: (order: AutomationOrderView) => void;
  onInvalidateLiveState: () => void;
  onInspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
  onClearWorkspaceError: () => void;
  pushToast: (message: string, tone?: 'info' | 'ok' | 'warn' | 'err') => void;
}

export const LiveSessionSupervisionPane = memo(function LiveSessionSupervisionPane({
  client,
  bundle,
  bundleStatus,
  bundleLoading,
  bundleFetching,
  bundleError,
  bundleErrorObj,
  bundleDataUpdatedAt,
  onRetryBundle,
  activeSession,
  activeStrategyName,
  activeStatusView,
  allowedLifecycle,
  busy,
  onLifecycle,
  onInspectSession,
  controlFreshness,
  positionManagement,
  protection,
  balanceMasked,
  gateModel,
  controlRead,
  onOpenControlDialog,
  accountFlow,
  ackOffer,
  onOpenAckDialog,
  onSelectSession,
  decisionDetail,
  conditionRows,
  policyUnavailable,
  recentFlow,
  activeTab,
  onTabChange,
  effectiveIntentId,
  onSelectDecision,
  effectiveKstDate,
  onKstDateChange,
  capabilities,
  realtimeStatus,
  onCancelOwnedOrder,
  onInspectOwnedOrder,
  onInvalidateLiveState,
  onInspectEvidence,
  onClearWorkspaceError,
  pushToast,
}: LiveSessionSupervisionPaneProps) {
  // The dialog is opened with a snapshot of the projection it was opened from and never re-reads it.
  const [releaseOpen, setReleaseOpen] = useState<{
    sessionId: string;
    market: string;
    quantity: string;
  } | null>(null);

  const offeredRelease = deriveReleaseOffer(activeSession);
  const releaseOffer =
    releaseOpen ??
    (offeredRelease
      ? {
          sessionId: activeSession.session_id,
          market: activeSession.market,
          quantity: offeredRelease.quantity,
        }
      : null);

  const decisionLoading = bundleLoading || (bundleFetching && !decisionDetail);
  const shortfallSessions = deriveShortfallSessions(bundle.roster, activeSession, accountFlow);
  const accountFlowAction = (
    <AccountFlowAckEntry
      offer={ackOffer}
      refreshing={bundleFetching}
      shortfallSessions={shortfallSessions}
      onSelectSession={onSelectSession}
      onRefresh={onRetryBundle}
      onOpen={() => {
        if (ackOffer.kind !== 'ready' || !accountFlow) return;
        onOpenAckDialog({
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

  return (
    <div className="flex-1 min-h-0 overflow-y-auto scroll-thin flex flex-col">
      <SessionHeader
        market={activeSession.market}
        interval={activeSession.decision_interval}
        strategyName={activeStrategyName}
        status={activeStatusView}
        allowed={allowedLifecycle}
        busy={busy}
        onPause={() => onLifecycle('pause')}
        onResume={() => onLifecycle('resume')}
        onStop={() => onLifecycle('stop')}
        onInspect={onInspectSession}
      />

      {/* The run model is not in the live session projection yet (backend request B5). */}
      <div className="shrink-0 px-3 py-1 border-b border-[var(--border)] bg-[var(--card)]">
        <EvidenceLine
          stale={controlFreshness.isStale || bundleError}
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
          observedAt={
            bundle.live_order_control?.observed_at_utc ??
            bundle.trading_control?.observed_at_utc ??
            null
          }
          receivedAt={
            bundleDataUpdatedAt > 0 ? new Date(bundleDataUpdatedAt).toISOString() : null
          }
        />
      </div>

      {bundleStatus === 'error' ? (
        <QueryState
          status="error"
          hasData
          subject="실투자 세션"
          error={bundleErrorObj}
          lastKnownAtMs={bundleDataUpdatedAt || null}
          onRetry={onRetryBundle}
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
            onInvalidateLiveState();
            onInspectEvidence({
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
        orderControlAvailable={
          bundle.live_order_control?.live_order_control_available ??
          controlRead.view.orderControlAvailable
        }
        accountFlow={accountFlow}
        balanceMasked={balanceMasked}
        accountFlowAction={accountFlowAction}
      />

      <TradingControlBlock read={controlRead} onOpen={onOpenControlDialog} />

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
      <div
        className="shrink-0 min-h-0 overflow-hidden"
        style={{ maxHeight: 'clamp(150px, 30vh, 280px)' }}
      >
        <DecisionDetail
          detail={decisionDetail}
          rows={conditionRows}
          loading={decisionLoading}
          failed={bundleError}
          policyLoading={bundleLoading}
          policyUnavailable={policyUnavailable}
          recentFlow={recentFlow}
        />
      </div>

      <LiveBlotterTabsSection
        client={client}
        bundle={bundle}
        activeSession={activeSession}
        activeTab={activeTab}
        onTabChange={onTabChange}
        effectiveIntentId={effectiveIntentId}
        onSelectDecision={onSelectDecision}
        recentFlow={recentFlow}
        effectiveKstDate={effectiveKstDate}
        onKstDateChange={onKstDateChange}
        capabilities={capabilities}
        realtimeStatus={realtimeStatus}
        onCancelOwnedOrder={onCancelOwnedOrder}
        onInspectOwnedOrder={onInspectOwnedOrder}
        busy={busy}
        bundleLoading={bundleLoading}
        bundleError={bundleError}
        onRetryBundle={onRetryBundle}
        accountFlow={accountFlow}
        accountFlowAction={accountFlowAction}
        onInspectEvidence={onInspectEvidence}
        onClearWorkspaceError={onClearWorkspaceError}
      />
    </div>
  );
});
