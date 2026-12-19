import { memo, useEffect, useState } from 'react';
import { ChevronDown, ChevronRight, Download, RefreshCw } from 'lucide-react';
import type { McpDesktopClient } from '@/lib/api';
import type {
  ModelResultSummary,
  PolicyOverviewEntry,
  RunHistoryEntry,
  RunResultSummary,
} from '@/lib/contracts';
import type { EvidenceRecord } from '@/state/workbench';
import { StatusBadge } from '@/components/ui/Primitives';
import {
  formatRunOptionLabel,
  resolveModelStrategyName,
} from './strategyWorkspaceModel';
import { PolicyDefinitionPanel } from './PolicyDefinitionPanel';

interface StrategyWorkspaceHeaderProps {
  client: McpDesktopClient;
  selectedPolicy: PolicyOverviewEntry | null;
  totalRunsCount: number;
  /** `loading` or `failed` means the run list is unknown: no count and no "none" may be claimed. */
  runsUnknown: 'loading' | 'failed' | null;
  visibleRuns: RunHistoryEntry[];
  activeRunId: string | null;
  summary: RunResultSummary | null;
  activeModel: ModelResultSummary | null;
  policyNameById: Map<string, string>;
  actionBusy: boolean;
  onSelectRun: (runId: string | null) => void;
  onSelectModel: (modelId: string) => void;
  onRefreshAll: () => void;
  onExportCsv: () => void;
  onInspectEvidence: (record: EvidenceRecord, open: boolean) => void;
}

export const StrategyWorkspaceHeader = memo(function StrategyWorkspaceHeader({
  client,
  selectedPolicy,
  totalRunsCount,
  runsUnknown,
  visibleRuns,
  activeRunId,
  summary,
  activeModel,
  policyNameById,
  actionBusy,
  onSelectRun,
  onSelectModel,
  onRefreshAll,
  onExportCsv,
  onInspectEvidence,
}: StrategyWorkspaceHeaderProps) {
  const [showDefinition, setShowDefinition] = useState(false);

  useEffect(() => {
    setShowDefinition(false);
  }, [selectedPolicy?.policy_id]);

  return (
    <header className="shrink-0 px-4 py-2.5 bg-[var(--card)] border-b border-[var(--border)] space-y-2">
      <div className="flex flex-wrap items-start justify-between gap-2">
        <div className="min-w-0 space-y-1">
          <div className="flex flex-wrap items-center gap-2">
            <h1 className="text-section font-semibold text-[var(--foreground)] truncate">
              {selectedPolicy ? selectedPolicy.name : '전략 · 백테스트'}
            </h1>
            {selectedPolicy ? (
              <>
                <StatusBadge
                  tone={selectedPolicy.origin === 'USER' ? 'info' : 'muted'}
                  mono={false}
                >
                  {selectedPolicy.origin === 'USER' ? 'AI/사용자' : '기본 내장'}
                </StatusBadge>
                <StatusBadge tone={selectedPolicy.referenced ? 'ok' : 'muted'} mono={false}>
                  {selectedPolicy.referenced ? '사용 중' : '미참조'}
                </StatusBadge>
              </>
            ) : (
              <StatusBadge tone={runsUnknown ? 'unknown' : 'muted'} mono={false}>
                {runsUnknown === 'failed'
                  ? '백테스트 건수 확인 못 함'
                  : runsUnknown === 'loading'
                    ? '백테스트 건수 조회 중'
                    : `전체 백테스트 ${totalRunsCount}건`}
              </StatusBadge>
            )}
          </div>

          {selectedPolicy ? (
            <div className="flex flex-wrap items-center gap-1.5 text-caption text-[var(--muted-foreground)]">
              {selectedPolicy.indicators_summary.map((ind, idx) => (
                <span
                  key={`hdr-ind-${idx}`}
                  className="px-1.5 py-0.5 rounded bg-[var(--background)] border border-[var(--border)] text-[var(--foreground)] num"
                >
                  {ind}
                </span>
              ))}
              {selectedPolicy.rules_summary ? <span>{selectedPolicy.rules_summary}</span> : null}
              {selectedPolicy.description &&
              selectedPolicy.description !== selectedPolicy.rules_summary ? (
                <span>· {selectedPolicy.description}</span>
              ) : null}
            </div>
          ) : (
            <p className="text-caption text-[var(--muted-foreground)]">
              AI가 MCP로 등록한 전략과 완료된 과거 백테스트 수익률·차트·체결 내역을 읽기 전용으로 확인합니다.
            </p>
          )}
        </div>

        <div className="flex flex-wrap items-center gap-1.5 shrink-0">
          {selectedPolicy ? (
            <button
              type="button"
              onClick={() => setShowDefinition((prev) => !prev)}
              className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption"
            >
              {showDefinition ? (
                <ChevronDown className="w-3.5 h-3.5" />
              ) : (
                <ChevronRight className="w-3.5 h-3.5" />
              )}
              <span>전략 정의 보기</span>
            </button>
          ) : null}

          <button
            type="button"
            onClick={onRefreshAll}
            className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption"
            title="새로고침"
          >
            <RefreshCw className="w-3 h-3" />
            <span>새로고침</span>
          </button>
        </div>
      </div>

      {selectedPolicy && showDefinition ? (
        <PolicyDefinitionPanel
          client={client}
          selectedPolicy={selectedPolicy}
          activeRunId={activeRunId}
          onInspectEvidence={onInspectEvidence}
        />
      ) : null}

      {/* Run & Model Selector Bar */}
      <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-[var(--border)]">
        <div className="flex flex-wrap items-center gap-1.5 min-w-0">
          <select
            value={activeRunId ?? ''}
            onChange={(e) => onSelectRun(e.target.value || null)}
            className="h-7 px-2 rounded border border-[var(--border)] bg-[var(--background)] text-caption max-w-[300px]"
            aria-label="백테스트 실행 선택"
          >
            {visibleRuns.length === 0 ? (
              <option value="">
                {runsUnknown === 'failed'
                  ? '백테스트 목록을 불러오지 못했습니다'
                  : runsUnknown === 'loading'
                    ? '백테스트 목록 조회 중'
                    : '백테스트 기록 없음'}
              </option>
            ) : (
              visibleRuns.map((run) => (
                <option key={run.run_id} value={run.run_id}>
                  {formatRunOptionLabel(run, policyNameById)}
                </option>
              ))
            )}
          </select>

          {summary && summary.models.length > 0 ? (
            <select
              value={activeModel?.model_id ?? ''}
              onChange={(e) => onSelectModel(e.target.value)}
              className="h-7 px-2 rounded border border-[var(--border)] bg-[var(--background)] text-caption max-w-[260px]"
              aria-label="모델 선택"
            >
              {summary.models.map((m) => (
                <option key={m.model_id} value={m.model_id}>
                  {m.market} · {resolveModelStrategyName(m, policyNameById)}
                </option>
              ))}
            </select>
          ) : null}
        </div>

        <div className="flex flex-wrap items-center gap-1.5">
          <button
            type="button"
            disabled={!activeModel || !summary || actionBusy}
            onClick={onExportCsv}
            className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption disabled:opacity-40"
          >
            <Download className="w-3 h-3" />
            <span>CSV 내보내기</span>
          </button>

        </div>
      </div>
    </header>
  );
});
