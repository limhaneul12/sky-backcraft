import { memo, type ReactNode } from 'react';
import { useQuery } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type {
  AutomationCapabilities,
  AutomationExternalAccountFlowProjection,
  AutomationOrderView,
  AutomationSessionView,
  LiveOpsBundleResponse,
  RealtimeStatus,
} from '@/lib/contracts';
import { selectMatchingDebriefReceipt } from '@/lib/liveops/debriefReceipt';
import type { EvidenceRecord } from '@/state/workbench';
import { BlotterTabs, type BlotterTabId } from './BlotterTabs';
import { DailyReviewTab } from './DailyReviewTab';
import type { DecisionFlow } from './DecisionDetail';
import { DecisionsTab } from './DecisionsTab';
import { OrdersTab } from './OrdersTab';
import { LiveAccountReconcilePanel } from './LiveAccountReconcilePanel';

interface LiveBlotterTabsSectionProps {
  client: McpDesktopClient;
  bundle: LiveOpsBundleResponse;
  activeSession: AutomationSessionView;
  activeTab: BlotterTabId;
  onTabChange: (tab: BlotterTabId) => void;
  effectiveIntentId: string | null;
  onSelectDecision: (intentId: string) => void;
  recentFlow: DecisionFlow | null;
  effectiveKstDate: string;
  onKstDateChange: (next: string | null) => void;
  capabilities: AutomationCapabilities | null;
  realtimeStatus: RealtimeStatus | null;
  onCancelOwnedOrder: (clientIdentifier: string) => void;
  onInspectOwnedOrder: (order: AutomationOrderView) => void;
  busy: boolean;
  bundleLoading: boolean;
  bundleError: boolean;
  onRetryBundle: () => void;
  accountFlow: AutomationExternalAccountFlowProjection | null;
  accountFlowAction: ReactNode;
  onInspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
  onClearWorkspaceError: () => void;
}

export const LiveBlotterTabsSection = memo(function LiveBlotterTabsSection({
  client,
  bundle,
  activeSession,
  activeTab,
  onTabChange,
  effectiveIntentId,
  onSelectDecision,
  recentFlow,
  effectiveKstDate,
  onKstDateChange,
  capabilities,
  realtimeStatus,
  onCancelOwnedOrder,
  onInspectOwnedOrder,
  busy,
  bundleLoading,
  bundleError,
  onRetryBundle,
  accountFlow,
  accountFlowAction,
  onInspectEvidence,
  onClearWorkspaceError,
}: LiveBlotterTabsSectionProps) {
  // Lazy baseline read ONLY when '일일 복기' tab is active AND backend omitted baseline in the bundle
  const baselineQuery = useQuery({
    queryKey: [
      'automation-baseline',
      client.getBaseUrl(),
      activeSession.session_id,
      bundle.server_utc_date,
    ],
    queryFn: ({ signal }) =>
      client.automationSessionBaseline(activeSession.session_id, bundle.server_utc_date, signal),
    enabled: bundle.baseline === null && activeTab === 'review',
    retry: false,
  });

  // One read of the session's episode summary, only while the review tab is open; a switch of
  // session or a close aborts it through the query signal.
  const performanceQuery = useQuery({
    queryKey: ['automation-performance', client.getBaseUrl(), activeSession.session_id],
    queryFn: ({ signal }) => client.automationSessionPerformance(activeSession.session_id, signal),
    enabled: activeTab === 'review',
    retry: false,
  });

  const dashboard = bundle.dashboard ?? null;
  const debrief = dashboard?.daily_debrief ?? null;
  const alexReceipt = selectMatchingDebriefReceipt(debrief, dashboard?.latest_alexandria_receipt);
  const effectiveBaseline = bundle.baseline ?? baselineQuery.data ?? null;

  return (
    <div className="min-h-[320px] flex-1 flex flex-col">
      <BlotterTabs activeTab={activeTab} onTabChange={onTabChange}>
        {activeTab === 'decisions' ? (
          <DecisionsTab
            rows={bundle.decisions ?? []}
            selectedIntentId={effectiveIntentId}
            onSelect={onSelectDecision}
            recentFlow={recentFlow}
            loading={bundleLoading}
            failed={bundleError}
            onRetry={onRetryBundle}
          />
        ) : null}

        {activeTab === 'orders' ? (
          <OrdersTab
            mode={activeSession.mode}
            orders={bundle.orders ?? []}
            capabilities={capabilities}
            realtimeStatus={realtimeStatus}
            onCancel={onCancelOwnedOrder}
            onInspect={onInspectOwnedOrder}
            busy={busy}
            loading={bundleLoading}
            failed={bundleError}
            onRetry={onRetryBundle}
          />
        ) : null}

        {activeTab === 'review' ? (
          <DailyReviewTab
            mode={activeSession.mode}
            kstDate={effectiveKstDate}
            onKstDateChange={(next) => onKstDateChange(next || null)}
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
            episodes={{
              summary: performanceQuery.data ? (performanceQuery.data.episode_summary ?? null) : undefined,
              loading: performanceQuery.isLoading,
              failed: performanceQuery.isError,
              error: performanceQuery.error,
              updatedAtMs: performanceQuery.dataUpdatedAt || null,
              onRetry: () => void performanceQuery.refetch(),
            }}
          />
        ) : null}

        {activeTab === 'account' ? (
          <LiveAccountReconcilePanel
            client={client}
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
            onInspectEvidence={onInspectEvidence}
            onClearWorkspaceError={onClearWorkspaceError}
          />
        ) : null}
      </BlotterTabs>
    </div>
  );
});
