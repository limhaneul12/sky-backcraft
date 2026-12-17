import { memo } from 'react';
import type { McpDesktopClient } from '@/lib/api';
import type { SendBadge } from '@/lib/liveops/sendState';
import type { ControlAction } from '@/lib/liveops/tradingControl';
import type { EvidenceRecord } from '@/state/workbench';
import { MarketOrderbookAndTradesPanel } from '@/components/MarketOrderbookAndTradesPanel';
import { QueryState, type QueryStateStatus } from '@/components/ui/QueryState';
import { TradingControlBlock, type TradingControlRead } from './TradingControlBlock';
import { LiveAccountReconcilePanel } from './LiveAccountReconcilePanel';
import { LiveDetailsDisclosure } from './LiveDetailsDisclosure';
import { SendEvidenceLine } from './LiveWorkspaceHeader';

interface LiveEmptySessionViewProps {
  client: McpDesktopClient;
  bundleStatus: QueryStateStatus;
  bundleError: unknown;
  onRetryBundle: () => void;
  controlRead: TradingControlRead;
  onOpenControlDialog: (action: ControlAction) => void;
  onInspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
  onClearWorkspaceError: () => void;
  sendBadge: SendBadge;
  sendEvidence: { text: string; inferred: boolean } | null;
  detailsOpen: boolean;
  onDetailsOpenChange: (open: boolean) => void;
  detailCodes: readonly string[];
}

/**
 * Below the status band when there is no session on screen. The band already says there is none
 * and who starts one; this view keeps only what the owner can act on without a session (trading
 * control, which a first session needs running) and puts the rest under "자세히".
 */
export const LiveEmptySessionView = memo(function LiveEmptySessionView({
  client,
  bundleStatus,
  bundleError,
  onRetryBundle,
  controlRead,
  onOpenControlDialog,
  onInspectEvidence,
  onClearWorkspaceError,
  sendBadge,
  sendEvidence,
  detailsOpen,
  onDetailsOpenChange,
  detailCodes,
}: LiveEmptySessionViewProps) {
  const bundleSettled = bundleStatus === 'empty' || bundleStatus === 'ready';
  return (
    <>
      {bundleSettled ? null : (
        <div className="shrink-0 p-3 border-b border-[var(--border)]">
          <QueryState
            status={bundleStatus}
            subject="실투자 세션"
            error={bundleError}
            onRetry={onRetryBundle}
            skeletonRows={3}
          />
        </div>
      )}

      {/* Account-wide, so it does not depend on a session or on the bundle read: it has its own
          status read, and a first LIVE session needs trading control running. */}
      <div className="mt-3">
        <TradingControlBlock read={controlRead} onOpen={onOpenControlDialog} />
      </div>

      <LiveDetailsDisclosure open={detailsOpen} onOpenChange={onDetailsOpenChange} detailCodes={detailCodes}>
        <SendEvidenceLine sendBadge={sendBadge} evidence={sendEvidence} />
        {bundleStatus === 'empty' ? (
          <div className="shrink-0 px-3 py-2.5 border-b border-[var(--border)] bg-[var(--background)]">
            <MarketOrderbookAndTradesPanel />
          </div>
        ) : null}

        <section aria-label="Upbit 실계좌 잔고 및 주문 조회" className="min-h-[280px] flex flex-col">
          <div className="shrink-0 px-3 py-2 bg-[var(--content)] border-b border-[var(--border)] flex items-center justify-between gap-2">
            <h2 className="text-section font-semibold">Upbit 실계좌 조회·대조</h2>
            <span className="text-caption text-[var(--meta)]">
              잔고·평균 매수가·미체결/종결 주문 (금액 숨김 설정 반영)
            </span>
          </div>
          <div className="flex-1 min-h-0 overflow-auto scroll-thin">
            <LiveAccountReconcilePanel
              client={client}
              onInspectEvidence={onInspectEvidence}
              onClearWorkspaceError={onClearWorkspaceError}
            />
          </div>
        </section>
      </LiveDetailsDisclosure>
    </>
  );
});
