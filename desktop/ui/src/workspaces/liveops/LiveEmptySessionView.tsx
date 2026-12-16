import { memo } from 'react';
import type { McpDesktopClient } from '@/lib/api';
import type { ControlAction } from '@/lib/liveops/tradingControl';
import type { EvidenceRecord } from '@/state/workbench';
import { MarketOrderbookAndTradesPanel } from '@/components/MarketOrderbookAndTradesPanel';
import { QueryState, type QueryStateStatus } from '@/components/ui/QueryState';
import { TradingControlBlock, type TradingControlRead } from './TradingControlBlock';
import { LiveAccountReconcilePanel } from './LiveAccountReconcilePanel';

interface LiveEmptySessionViewProps {
  client: McpDesktopClient;
  bundleStatus: QueryStateStatus;
  bundleError: unknown;
  onRetryBundle: () => void;
  controlRead: TradingControlRead;
  onOpenControlDialog: (action: ControlAction) => void;
  onInspectEvidence: (record: EvidenceRecord, open?: boolean) => void;
  onClearWorkspaceError: () => void;
}

export const LiveEmptySessionView = memo(function LiveEmptySessionView({
  client,
  bundleStatus,
  bundleError,
  onRetryBundle,
  controlRead,
  onOpenControlDialog,
  onInspectEvidence,
  onClearWorkspaceError,
}: LiveEmptySessionViewProps) {
  return (
    <div className="flex-1 min-h-0 flex flex-col overflow-y-auto scroll-thin">
      <div className="shrink-0 p-3 border-b border-[var(--border)]">
        <QueryState
          status={bundleStatus === 'ready' ? 'empty' : bundleStatus}
          subject="실투자 세션"
          error={bundleError}
          onRetry={onRetryBundle}
          skeletonRows={3}
          empty={{
            title: '활성 실투자(LIVE) 전략 세션이 없습니다',
            description:
              'AI 에이전트(MCP)에게 실투자 세션을 등록하도록 요청하면 이 화면에서 판단 근거·위험 한도·주문 상태를 관제하고, 일시정지·재개·종료와 상단의 실주문 전송 스위치·긴급 정지(E-STOP)를 사용할 수 있습니다. 계좌 전체의 주문 승인(거래 제어)은 세션이 없어도 아래 "거래 제어"에서 시작·재개·일시정지할 수 있습니다. LIVE 세션을 시작하기 전에 거래 제어가 정상 가동인지 확인하세요.',
          }}
        />
      </div>

      {/* Account-wide, so it does not depend on a session or on the bundle read: it has its own
          status read, and a first LIVE session needs trading control running. */}
      <TradingControlBlock read={controlRead} onOpen={onOpenControlDialog} />

      {bundleStatus === 'empty' ? (
        <div className="shrink-0 px-3 py-2.5 border-b border-[var(--border)] bg-[var(--background)]">
          <MarketOrderbookAndTradesPanel />
        </div>
      ) : null}

      <section
        aria-label="Upbit 실계좌 잔고 및 주문 조회"
        className="flex-1 min-h-[280px] flex flex-col"
      >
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
    </div>
  );
});
