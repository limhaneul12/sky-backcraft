import { memo } from 'react';
import { useQuery } from '@tanstack/react-query';
import { FileText } from 'lucide-react';
import type { McpDesktopClient } from '@/lib/api';
import type { PolicyOverviewEntry, PolicyRevision } from '@/lib/contracts';
import type { EvidenceRecord } from '@/state/workbench';
import { QueryState } from '@/components/ui/QueryState';
import { STRATEGY_LABEL_KO } from './strategyWorkspaceModel';

interface PolicyDefinitionPanelProps {
  client: McpDesktopClient;
  selectedPolicy: PolicyOverviewEntry;
  activeRunId: string | null;
  onInspectEvidence: (record: EvidenceRecord, open: boolean) => void;
}

export const PolicyDefinitionPanel = memo(function PolicyDefinitionPanel({
  client,
  selectedPolicy,
  activeRunId,
  onInspectEvidence,
}: PolicyDefinitionPanelProps) {
  // 1-trip lazy full policy definition query when user opens "전략 정의 보기"
  const policyDefinitionQuery = useQuery<PolicyRevision | null>({
    queryKey: ['policy-detail', client.getBaseUrl(), selectedPolicy.policy_id, activeRunId],
    queryFn: async ({ signal }) =>
      client.fetchPolicyDetail(
        { policy_id: selectedPolicy.policy_id, run_id: activeRunId },
        signal,
      ),
    retry: false,
  });

  const handleInspectSelectedPolicy = () => {
    onInspectEvidence(
      {
        kind: '전략 정의',
        title: selectedPolicy.name,
        subtitle: selectedPolicy.rules_summary,
        immutableIds: [
          { label: 'policy_id', value: selectedPolicy.policy_id },
          { label: 'head_revision_id', value: selectedPolicy.head_revision_id },
        ],
        rawJson: policyDefinitionQuery.data ?? selectedPolicy,
      },
      true,
    );
  };

  return (
    <div className="p-2.5 rounded border border-[var(--border)] bg-[var(--background)] space-y-2 text-caption">
      <div className="flex items-center justify-between gap-2">
        <div className="font-semibold text-[var(--foreground)] inline-flex items-center gap-1.5">
          <FileText className="w-3.5 h-3.5 text-[var(--primary)]" />
          <span>전략 구조 요약 (리비전 {selectedPolicy.revision_count}개)</span>
        </div>
        <button
          type="button"
          onClick={handleInspectSelectedPolicy}
          className="h-6 px-2 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)]"
        >
          상세 원문 보기
        </button>
      </div>
      {policyDefinitionQuery.isLoading ||
      (policyDefinitionQuery.isError && !policyDefinitionQuery.data) ? (
        <QueryState
          status={policyDefinitionQuery.isError ? 'error' : 'loading'}
          subject="전략 상세 정의"
          error={policyDefinitionQuery.error}
          onRetry={() => void policyDefinitionQuery.refetch()}
          skeletonRows={2}
        />
      ) : policyDefinitionQuery.data ? (
        <div className="space-y-1 text-[var(--muted-foreground)]">
          <div>
            <span className="text-[var(--foreground)] font-medium">설명: </span>
            {policyDefinitionQuery.data.snapshot.definition.description || '설명 없음'}
          </div>
          {policyDefinitionQuery.data.snapshot.definition.program.kind === 'RULES' ? (
            <div className="flex flex-wrap gap-2">
              <span>
                지표 {policyDefinitionQuery.data.snapshot.definition.program.program.indicators.length}개
              </span>
              <span>
                · 상태 변수 {policyDefinitionQuery.data.snapshot.definition.program.program.states.length}개
              </span>
              <span>
                · 매매 규칙 {policyDefinitionQuery.data.snapshot.definition.program.program.rules.length}개
              </span>
              <span>
                · 기본 행동:{' '}
                {policyDefinitionQuery.data.snapshot.definition.program.program.fallback.kind === 'HOLD'
                  ? '관망(HOLD)'
                  : '비중 목표'}
              </span>
            </div>
          ) : (
            <div>
              내장 전략 유형:{' '}
              {STRATEGY_LABEL_KO[policyDefinitionQuery.data.snapshot.family] ??
                policyDefinitionQuery.data.snapshot.family}
            </div>
          )}
        </div>
      ) : (
        <div className="text-[var(--muted-foreground)]">
          {selectedPolicy.rules_summary || '상세 원문 보기 버튼에서 전체 JSON 정의를 확인할 수 있습니다.'}
        </div>
      )}
    </div>
  );
});
