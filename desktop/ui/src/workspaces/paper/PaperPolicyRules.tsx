import { useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { ChevronDown, ChevronRight } from 'lucide-react';
import type { McpDesktopClient } from '@/lib/api';
import type { PolicyConditionRole, PolicyRevision, PolicyRevisionRef } from '@/lib/contracts';
import { QueryState } from '@/components/ui/QueryState';
import { STRATEGY_LABEL_KO } from '../strategy/strategyWorkspaceModel';
import { describeIndicator, describeRule, describeTarget, indicatorLabels } from './policyRuleText';

const ROLE_KO: Record<PolicyConditionRole, string> = {
  UNSPECIFIED: '',
  ENTRY: '진입',
  ENTRY_QUOTA: '진입 한도',
  FILTER: '필터',
  EXIT: '청산',
  CLASSIFICATION: '분류',
};

/** Cache key of one policy read; `revisionId` null is the policy's head revision. */
export const policyDetailKey = (client: McpDesktopClient, policyId: string, revisionId: string | null) =>
  ['policy-detail', client.getBaseUrl(), policyId, null, revisionId] as const;

/** The rules of the exact policy revision a paper session runs, read on demand. */
export function PaperPolicyRules({
  client,
  policyRef,
  rulesSummary,
}: {
  client: McpDesktopClient;
  policyRef: PolicyRevisionRef;
  /** The server's one-line count ("규칙 5개 · 상태 1개 · 기본 HOLD"), shown as the hint of the closed control. */
  rulesSummary: string;
}) {
  const [open, setOpen] = useState(false);
  const Icon = open ? ChevronDown : ChevronRight;
  const query = useQuery<PolicyRevision>({
    queryKey: policyDetailKey(client, policyRef.policy_id, policyRef.revision_id),
    queryFn: ({ signal }) =>
      client.fetchPolicyDetail({ policy_id: policyRef.policy_id, revision_id: policyRef.revision_id }, signal),
    enabled: open,
    retry: false,
  });
  const revision = query.data ?? null;

  return (
    <div className="text-caption">
      <button
        type="button"
        aria-expanded={open}
        data-testid="paper-policy-rules-toggle"
        onClick={() => setOpen((value) => !value)}
        className="inline-flex items-center gap-1 font-semibold text-[var(--foreground)] hover:underline"
      >
        <Icon className="w-3.5 h-3.5" aria-hidden="true" />
        정책 규칙
        {rulesSummary ? <span className="font-normal text-[var(--muted-foreground)]">· {rulesSummary}</span> : null}
      </button>
      {open ? (
        <div data-testid="paper-policy-rules" className="mt-1.5 pl-5 space-y-1.5">
          {query.isPending || (query.isError && !revision) ? (
            <QueryState
              status={query.isError ? 'error' : 'loading'}
              subject="정책 규칙"
              error={query.error}
              onRetry={() => void query.refetch()}
              skeletonRows={2}
            />
          ) : revision ? (
            <RevisionRules revision={revision} />
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

function RevisionRules({ revision }: { revision: PolicyRevision }) {
  const { definition, family, revision_number: number } = revision.snapshot;
  const program = definition.program;
  if (program.kind !== 'RULES') {
    return (
      <p className="text-[var(--muted-foreground)]">
        내장 전략 · {STRATEGY_LABEL_KO[family] ?? family} · 리비전 r{number}
      </p>
    );
  }
  const rules = program.program;
  const labels = indicatorLabels(rules.indicators);
  const roleOf = (ruleId: string) => {
    const found = rules.condition_roles?.find((decl) => decl.ast_path.startsWith(`rule:${ruleId}:`) && decl.role !== 'UNSPECIFIED');
    return found ? ROLE_KO[found.role] : '';
  };
  return (
    <div className="space-y-1.5">
      <p className="text-[var(--muted-foreground)]">
        {definition.name} · 리비전 r{number}
        {definition.description ? ` · ${definition.description}` : ''}
      </p>
      {rules.indicators.length > 0 ? (
        <p className="num text-[var(--muted-foreground)] break-words">지표 {rules.indicators.map(describeIndicator).join(' · ')}</p>
      ) : null}
      <ol className="space-y-1.5">
        {rules.rules.map((rule) => {
          const text = describeRule(rule, labels);
          const role = roleOf(rule.id);
          return (
            <li key={rule.id} className="break-words [overflow-wrap:anywhere]">
              <span className="font-semibold text-[var(--foreground)]">
                {role ? `${role} · ` : ''}
                {text.id}
              </span>
              <div className="num text-[var(--muted-foreground)]">
                조건 {text.when}
              </div>
              <div className="num text-[var(--foreground)]">→ {text.then}</div>
            </li>
          );
        })}
      </ol>
      <p className="text-[var(--muted-foreground)]">
        어느 규칙도 맞지 않으면: {describeTarget(rules.fallback, labels)}
        {rules.states.length > 0 ? ` · 상태 변수 ${rules.states.length}개` : ''}
      </p>
    </div>
  );
}
