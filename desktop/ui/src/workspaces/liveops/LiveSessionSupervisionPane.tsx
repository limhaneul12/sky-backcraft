import { memo } from 'react';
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
import type { AccountReadState } from './useAccountRead';
import { buyRefusals } from '@/lib/liveops/causes';
import type { ControlFreshnessView } from '@/lib/liveops/controlFreshness';
import type { PositionManagement } from '@/lib/liveops/positionManagement';
import type { ProtectionView } from '@/lib/liveops/protection';
import type { GateModel } from '@/lib/liveops/readiness';
import type { SendBadge } from '@/lib/liveops/sendState';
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
import { ReadinessGate } from './ReadinessGate';
import { LiveDetailsDisclosure } from './LiveDetailsDisclosure';
import { SendEvidenceLine } from './LiveWorkspaceHeader';
import { TradingControlBlock, type TradingControlRead } from './TradingControlBlock';
import { LiveBlotterTabsSection } from './LiveBlotterTabsSection';
import {
  ackTargetOf,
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
  /** The fresh account read the acknowledgement's stale button takes, and its last result. */
  accountRead: AccountReadState;
  onReadAccount: () => void;
  activeSession: AutomationSessionView;
  busy: boolean;
  sendBadge: SendBadge;
  sendEvidence: { text: string; inferred: boolean } | null;
  detailsOpen: boolean;
  onDetailsOpenChange: (open: boolean) => void;
  detailCodes: readonly string[];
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
  onInspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
  onClearWorkspaceError: () => void;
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
  accountRead,
  onReadAccount,
  activeSession,
  busy,
  sendBadge,
  sendEvidence,
  detailsOpen,
  onDetailsOpenChange,
  detailCodes,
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
  onInspectEvidence,
  onClearWorkspaceError,
}: LiveSessionSupervisionPaneProps) {
  const decisionLoading = bundleLoading || (bundleFetching && !decisionDetail);
  const shortfallSessions = deriveShortfallSessions(bundle.roster, activeSession, accountFlow);
  const accountFlowAction = (
    <AccountFlowAckEntry
      offer={ackOffer}
      refreshing={bundleFetching}
      shortfallSessions={shortfallSessions}
      onSelectSession={onSelectSession}
      accountRead={accountRead}
      onRefresh={onReadAccount}
      onOpen={() => {
        const target = ackTargetOf(activeSession, accountFlow, ackOffer);
        if (target) onOpenAckDialog(target);
      }}
    />
  );

  return (
    <LiveDetailsDisclosure open={detailsOpen} onOpenChange={onDetailsOpenChange} detailCodes={detailCodes}>
      <SendEvidenceLine sendBadge={sendBadge} evidence={sendEvidence} />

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
          subject="실거래 세션"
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

      {activeSession.mode === 'LIVE' && positionManagement?.position === 'held' ? (
        <p
          data-testid="local-stop-note"
          className="shrink-0 px-3 py-1.5 text-caption text-[var(--muted-foreground)] border-b border-[var(--border)]"
        >
          앱이 닫혀 있거나 Mac이 잠자기 상태이면 손절이 작동하지 않습니다 · 업비트는 거래소 쪽 손절 주문을 지원하지 않습니다
        </p>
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
        unresolvedOrderCount={activeSession?.unresolved_order_count}
        recoveryReason={activeSession?.recovery_reason}
        buyRefusals={buyRefusals(activeSession)}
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
    </LiveDetailsDisclosure>
  );
});
