import { memo, useMemo, useState } from 'react';
import { Layers, Search, Sparkles, Trash2 } from 'lucide-react';
import type { PolicyOverviewEntry } from '@/lib/contracts';
import { StatusBadge } from '@/components/ui/Primitives';
import { QueryState, type QueryStateStatus } from '@/components/ui/QueryState';
import type { OriginFilter } from './strategyWorkspaceModel';

interface PolicyCatalogRailProps {
  policies: PolicyOverviewEntry[];
  policiesLoaded: boolean;
  policiesStatus: QueryStateStatus;
  policiesError: unknown;
  policiesDataUpdatedAt: number;
  onRetryPolicies: () => void;
  runsLoaded: boolean;
  runsCount: number;
  selectedPolicyId: string | null;
  actionBusy: boolean;
  onSelectAllRuns: () => void;
  onSelectPolicy: (policyId: string) => void;
  onRequestPrune: () => void;
  onRequestDeletePolicy: (policy: PolicyOverviewEntry) => void;
}

export const PolicyCatalogRail = memo(function PolicyCatalogRail({
  policies,
  policiesLoaded,
  policiesStatus,
  policiesError,
  policiesDataUpdatedAt,
  onRetryPolicies,
  runsLoaded,
  runsCount,
  selectedPolicyId,
  actionBusy,
  onSelectAllRuns,
  onSelectPolicy,
  onRequestPrune,
  onRequestDeletePolicy,
}: PolicyCatalogRailProps) {
  const [searchQuery, setSearchQuery] = useState('');
  const [originFilter, setOriginFilter] = useState<OriginFilter>('all');

  const userPolicyCount = useMemo(
    () => policies.filter((p) => p.origin === 'USER').length,
    [policies],
  );
  const builtinPolicyCount = useMemo(
    () => policies.filter((p) => p.origin === 'BUILTIN').length,
    [policies],
  );

  const filteredPolicies = useMemo(() => {
    const q = searchQuery.trim().toLowerCase();
    return policies.filter((p) => {
      if (originFilter === 'user' && p.origin !== 'USER') return false;
      if (originFilter === 'builtin' && p.origin !== 'BUILTIN') return false;
      if (!q) return true;
      return (
        p.name.toLowerCase().includes(q) ||
        p.description.toLowerCase().includes(q) ||
        p.rules_summary.toLowerCase().includes(q) ||
        p.indicators_summary.some((ind) => ind.toLowerCase().includes(q))
      );
    });
  }, [originFilter, policies, searchQuery]);

  const filterOptions: Array<[OriginFilter, string]> = [
    ['all', `전체 ${policiesLoaded ? policies.length : '—'}`],
    ['user', `내 전략(USER) ${policiesLoaded ? userPolicyCount : '—'}`],
    ['builtin', `기본 내장 ${policiesLoaded ? builtinPolicyCount : '—'}`],
  ];

  return (
    <aside
      aria-label="AI 등록 전략"
      className="w-72 shrink-0 border-r border-[var(--border)] bg-[var(--content)] flex flex-col min-h-0"
    >
      <div className="shrink-0 p-3 border-b border-[var(--border)] space-y-2 bg-[var(--card)]">
        <div className="flex items-center justify-between gap-2">
          <div className="flex items-center gap-1.5 min-w-0">
            <Sparkles className="w-3.5 h-3.5 text-[var(--primary)] shrink-0" />
            <h2 className="text-section font-semibold truncate">AI 등록 전략</h2>
          </div>
          <StatusBadge tone="muted">{policiesLoaded ? `${policies.length}개` : '—'}</StatusBadge>
        </div>

        <div className="relative">
          <Search className="w-3.5 h-3.5 text-[var(--muted-foreground)] absolute left-2 top-1/2 -translate-y-1/2 pointer-events-none" />
          <input
            type="text"
            value={searchQuery}
            onChange={(e) => setSearchQuery(e.target.value)}
            placeholder="전략 이름·지표 검색…"
            aria-label="전략 검색"
            className="control-field w-full h-7 pl-7 pr-2 text-body"
          />
        </div>

        <div className="flex items-center gap-1 text-caption" role="group" aria-label="전략 출처 필터">
          {filterOptions.map(([filterKey, label]) => (
            <button
              key={filterKey}
              type="button"
              aria-pressed={originFilter === filterKey}
              onClick={() => setOriginFilter(filterKey)}
              className={`flex-1 h-6 px-1 rounded border truncate transition-colors ${
                originFilter === filterKey
                  ? 'border-[var(--primary)] bg-[var(--primary)]/14 text-[var(--foreground)] font-semibold'
                  : 'border-[var(--border)] bg-[var(--background)] text-[var(--muted-foreground)] hover:text-[var(--foreground)]'
              }`}
            >
              {label}
            </button>
          ))}
        </div>

        <button
          type="button"
          disabled={actionBusy}
          onClick={onRequestPrune}
          className="w-full h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--error)] hover:text-[var(--error)] text-caption font-medium inline-flex items-center justify-center gap-1.5 transition-colors disabled:opacity-40"
        >
          <Trash2 className="w-3 h-3" />
          <span>미참조 전략·백테스트 정리</span>
        </button>
      </div>

      {/* Top "전체 백테스트 보기" option */}
      <div className="shrink-0 p-2 border-b border-[var(--border)]">
        <button
          type="button"
          data-selected={selectedPolicyId === null}
          onClick={onSelectAllRuns}
          className="session-card w-full px-2.5 py-2 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] text-left flex items-center justify-between gap-2 transition-colors"
        >
          <span className="inline-flex items-center gap-1.5 font-semibold text-[var(--foreground)]">
            <Layers className="w-3.5 h-3.5 text-[var(--primary)]" />
            <span>전체 백테스트 보기</span>
          </span>
          <StatusBadge tone={selectedPolicyId === null ? 'info' : 'muted'}>
            {runsLoaded ? `${runsCount}건` : '—'}
          </StatusBadge>
        </button>
      </div>

      {/* Strategy cards */}
      <div className="flex-1 min-h-0 overflow-y-auto scroll-thin p-2 space-y-2">
        {policiesStatus === 'loading' || (policiesStatus === 'error' && !policiesLoaded) ? (
          <QueryState
            status={policiesStatus}
            subject="전략 목록"
            error={policiesError}
            onRetry={onRetryPolicies}
            skeletonRows={3}
          />
        ) : filteredPolicies.length === 0 ? (
          <div className="p-3 text-center text-[var(--muted-foreground)] leading-relaxed">
            {policies.length === 0
              ? '등록된 전략이 없습니다. AI 에이전트(MCP)에게 전략을 등록하도록 요청하십시오.'
              : '검색 조건에 맞는 전략이 없습니다.'}
          </div>
        ) : (
          <>
            {policiesStatus === 'error' ? (
              <QueryState
                status="error"
                hasData
                subject="전략 목록"
                error={policiesError}
                lastKnownAtMs={policiesDataUpdatedAt || null}
                onRetry={onRetryPolicies}
              />
            ) : null}
            {filteredPolicies.map((policy) => (
              <PolicyCatalogCard
                key={policy.policy_id}
                policy={policy}
                isSelected={selectedPolicyId === policy.policy_id}
                actionBusy={actionBusy}
                onSelect={onSelectPolicy}
                onRequestDelete={onRequestDeletePolicy}
              />
            ))}
          </>
        )}
      </div>
    </aside>
  );
});

function PolicyCatalogCard({
  policy,
  isSelected,
  actionBusy,
  onSelect,
  onRequestDelete,
}: {
  policy: PolicyOverviewEntry;
  isSelected: boolean;
  actionBusy: boolean;
  onSelect: (policyId: string) => void;
  onRequestDelete: (policy: PolicyOverviewEntry) => void;
}) {
  const canDelete = policy.origin === 'USER' && !policy.referenced;

  return (
    <div
      data-selected={isSelected}
      role="button"
      tabIndex={0}
      onClick={() => onSelect(policy.policy_id)}
      onKeyDown={(e) => {
        if (e.key === 'Enter' || e.key === ' ') {
          e.preventDefault();
          onSelect(policy.policy_id);
        }
      }}
      className="session-card w-full p-2.5 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] text-left space-y-1.5 cursor-pointer transition-colors"
    >
      <div className="flex items-start justify-between gap-1.5">
        <div className="font-semibold text-[var(--foreground)] leading-snug break-words min-w-0">
          {policy.name}
        </div>
        {canDelete ? (
          <button
            type="button"
            disabled={actionBusy}
            onClick={(e) => {
              e.stopPropagation();
              onRequestDelete(policy);
            }}
            aria-label={`${policy.name} 삭제`}
            className="shrink-0 h-6 px-1.5 rounded badge-err text-caption hover:opacity-90 disabled:opacity-40"
          >
            삭제
          </button>
        ) : null}
      </div>

      <div className="flex flex-wrap items-center gap-1">
        <StatusBadge tone={policy.origin === 'USER' ? 'info' : 'muted'} mono={false}>
          {policy.origin === 'USER' ? 'AI/사용자' : '기본 내장'}
        </StatusBadge>
        <StatusBadge tone={policy.referenced ? 'ok' : 'muted'} mono={false}>
          {policy.referenced ? '사용 중' : '미참조'}
        </StatusBadge>
      </div>

      {policy.indicators_summary.length > 0 ? (
        <div className="flex flex-wrap gap-1">
          {policy.indicators_summary.slice(0, 4).map((ind, idx) => (
            <span
              key={`${policy.policy_id}-ind-${idx}`}
              className="px-1.5 py-0.5 rounded bg-[var(--background)] border border-[var(--border)] text-caption text-[var(--foreground)] num"
            >
              {ind}
            </span>
          ))}
          {policy.indicators_summary.length > 4 ? (
            <span className="px-1 py-0.5 text-caption text-[var(--muted-foreground)] num">
              +{policy.indicators_summary.length - 4}
            </span>
          ) : null}
        </div>
      ) : null}

      {policy.rules_summary || policy.description ? (
        <p className="text-caption text-[var(--muted-foreground)] line-clamp-2 leading-snug">
          {policy.rules_summary || policy.description}
        </p>
      ) : null}

      <div className="pt-0.5 flex flex-wrap items-center gap-1.5 text-caption text-[var(--muted-foreground)] num">
        <span>백테스트 {policy.run_count}회</span>
        {policy.active_paper_count > 0 ? (
          <StatusBadge tone="info" mono={false}>
            모의 {policy.active_paper_count}
          </StatusBadge>
        ) : null}
        {policy.active_live_count > 0 ? (
          <StatusBadge tone="warn" mono={false}>
            실전 {policy.active_live_count}
          </StatusBadge>
        ) : null}
      </div>
    </div>
  );
}
