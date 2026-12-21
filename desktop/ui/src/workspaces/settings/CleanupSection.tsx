import { memo, useLayoutEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { Trash2 } from 'lucide-react';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { useWorkbench } from '@/state/workbench';
import type { PaperSessionOverviewDto, PolicyOverviewEntry, PolicyOverviewPage } from '@/lib/contracts';
import { confirmCopyFor, type PaperConfirm } from '../paper/paperModel';
import { usePaperOverview } from '../paper/usePaperOverview';
import {
  buildStrategyConfirmCopy,
  executeStrategyConfirmAction,
  fetchPoliciesOverviewWithFallback,
  formatRunOptionLabel,
  strategyConfirmErrorFallback,
  type StrategyConfirmAction,
} from '../strategy/strategyWorkspaceModel';

/** Rows drawn per list. Larger sets are handled by the bulk actions, which name their own count. */
const ROW_LIMIT = 20;

type Pending =
  | { scope: 'strategy'; action: StrategyConfirmAction; runId: string | null }
  | { scope: 'paper'; action: PaperConfirm };

const rowButton =
  'h-6 px-2 rounded border border-[var(--border-control)] text-[var(--error-text)] hover:border-[var(--error)] disabled:opacity-40 inline-flex items-center gap-1 text-caption';

function Group({ title, note, actions, children }: {
  title: string;
  note?: string;
  actions?: React.ReactNode;
  children: React.ReactNode;
}) {
  return (
    <div className="space-y-1.5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="font-semibold">{title}</h3>
        {actions ? <div className="flex flex-wrap items-center gap-1.5">{actions}</div> : null}
      </div>
      {note ? <p className="text-caption text-[var(--muted-foreground)]">{note}</p> : null}
      {children}
    </div>
  );
}

function Rows({ items, total, empty }: {
  items: { key: string; label: string; onDelete: () => void; disabled: boolean }[];
  total: number;
  empty: string;
}) {
  if (items.length === 0) return <p className="text-caption text-[var(--muted-foreground)]">{empty}</p>;
  return (
    <ul className="rounded border border-[var(--border)] divide-y divide-[var(--border)] bg-[var(--background)]">
      {items.slice(0, ROW_LIMIT).map((item) => (
        <li key={item.key} className="px-2.5 py-1 flex items-center justify-between gap-2 text-caption">
          <span className="min-w-0 truncate" title={item.label}>{item.label}</span>
          <button type="button" disabled={item.disabled} onClick={item.onDelete} className={rowButton} aria-label={`삭제: ${item.label}`}>
            <Trash2 className="w-3 h-3" aria-hidden="true" />
            삭제
          </button>
        </li>
      ))}
      {total > ROW_LIMIT ? (
        <li className="px-2.5 py-1 text-caption text-[var(--muted-foreground)]">외 {total - ROW_LIMIT}건 (최근 {ROW_LIMIT}건만 표시)</li>
      ) : null}
    </ul>
  );
}

export const CleanupSection = memo(function CleanupSection({ onError }: { onError: (message: string | null) => void }) {
  const { client, pushToast } = useWorkbench();
  const queryClient = useQueryClient();
  const [pending, setPending] = useState<Pending | null>(null);
  const [busy, setBusy] = useState(false);
  const [dialogError, setDialogError] = useState<string | null>(null);
  const scope = useRef(client);

  useLayoutEffect(() => {
    scope.current = client;
    setPending(null);
    setBusy(false);
    setDialogError(null);
    return () => {
      scope.current = null;
    };
  }, [client]);

  // Same keys as the research screens, so the cache is shared and nothing is read twice.
  const policiesQuery = useQuery<PolicyOverviewPage>({
    queryKey: ['policies-overview', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('MCP client unavailable');
      return fetchPoliciesOverviewWithFallback(client, signal);
    },
    enabled: Boolean(client),
    retry: false,
  });
  const runsQuery = useQuery({
    queryKey: ['history-runs', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('MCP client unavailable');
      return client.historyQueryRuns(50, signal);
    },
    enabled: Boolean(client),
    retry: false,
  });
  const paperQuery = usePaperOverview(client);

  const policies = useMemo(
    () => (policiesQuery.data?.items ?? []).filter((p) => p.origin === 'USER'),
    [policiesQuery.data],
  );
  const policyNameById = useMemo(
    () => new Map((policiesQuery.data?.items ?? []).map((p) => [p.policy_id, p.name])),
    [policiesQuery.data],
  );
  const runs = runsQuery.data?.items ?? [];
  const sessions = paperQuery.data?.sessions ?? [];
  const stoppedSessions = sessions.filter((s) => s.session.state === 'STOPPED');
  const activeCount = paperQuery.data?.active_count ?? null;
  const stoppedCount = paperQuery.data?.stopped_count ?? null;
  const unreferenced = policiesQuery.data?.unreferenced_user_count ?? null;

  const copy =
    pending === null
      ? null
      : pending.scope === 'strategy'
        ? buildStrategyConfirmCopy(pending.action, unreferenced, pending.runId)
        : confirmCopyFor(pending.action, { activeCount: activeCount ?? 0, stoppedCount: stoppedCount ?? 0 });

  const run = async () => {
    if (!client || !pending) return;
    const mine = pending;
    setBusy(true);
    setDialogError(null);
    onError(null);
    try {
      if (mine.scope === 'strategy') {
        const { toastMessage } = await executeStrategyConfirmAction({
          pending: mine.action,
          client,
          queryClient,
          selectedPolicyId: null,
          activeRunId: mine.runId,
          onClearPolicySelection: () => {},
          onClearRunSelection: () => {},
        });
        if (scope.current !== client) return;
        if (toastMessage) pushToast(toastMessage, 'ok');
      } else {
        let message: string;
        if (mine.action.kind === 'stop-all') {
          const res = await client.stopAllPaperSessions();
          message = `진행 중인 모의투자 세션 ${res.stopped_count}건을 일괄 종료했습니다.`;
        } else if (mine.action.kind === 'prune-stopped') {
          const res = await client.pruneStorage({ target: 'paper_stopped', keep_recent: 0, compact: false });
          message = `종료된 모의투자 세션 ${res.deleted_paper_sessions}건을 일괄 삭제했습니다.`;
        } else if (mine.action.kind === 'delete') {
          await client.deleteResource('paper_session', mine.action.entry.session.session_id);
          message = `모의투자 세션을 삭제했습니다: ${mine.action.entry.strategy_name}`;
        } else {
          return;
        }
        if (scope.current !== client) return;
        await Promise.all(
          ['paper-sessions', 'paper-sessions-summary', 'storage-usage'].map((key) =>
            queryClient.invalidateQueries({ queryKey: [key] }),
          ),
        );
        pushToast(message, 'ok');
      }
      if (scope.current === client) setPending(null);
    } catch (err) {
      if (scope.current !== client) return;
      setDialogError(
        err instanceof Error
          ? err.message
          : mine.scope === 'strategy'
            ? strategyConfirmErrorFallback(mine.action.kind)
            : '모의투자 정리 실패',
      );
    } finally {
      if (scope.current === client) setBusy(false);
    }
  };

  const ask = (next: Pending) => {
    setDialogError(null);
    setPending(next);
  };
  const off = !client || busy;
  // Rows draws its own empty line, so a loaded list is always "ready" here.
  const status = (q: { isPending: boolean; isError: boolean; data: unknown }) =>
    deriveQueryStatus({ isPending: q.isPending && Boolean(client), isError: q.isError, hasData: q.data !== undefined, isEmpty: false });
  const retry = (q: { refetch: () => unknown }) => () => void q.refetch();

  return (
    <section
      id="set-cleanup"
      aria-label="정리"
      className="scroll-mt-2 bg-[var(--card)] border border-[var(--border)] rounded p-4 space-y-4 lg:col-span-2"
    >
      <div className="flex items-center gap-2 font-semibold text-section">
        <Trash2 className="w-4 h-4 text-[var(--primary)]" />
        <span>정리</span>
      </div>
      <p className="text-caption text-[var(--muted-foreground)]">
        기록을 이 기기에서 지웁니다. 실주문과 실계좌에는 영향이 없으며, 지운 기록은 되돌릴 수 없습니다. 모든 항목은 실행 전에 한 번 더 확인합니다.
      </p>

      <Group
        title="모의투자 세션"
        actions={
          <>
            <button
              type="button"
              disabled={off || !activeCount}
              onClick={() => ask({ scope: 'paper', action: { kind: 'stop-all' } })}
              className="h-7 px-2.5 rounded badge-err font-medium disabled:opacity-40"
            >
              모의 전체 정지 ({activeCount ?? '—'}건)
            </button>
            <button
              type="button"
              disabled={off || !stoppedCount}
              onClick={() => ask({ scope: 'paper', action: { kind: 'prune-stopped' } })}
              className={rowButton}
            >
              종료된 세션 전체 삭제 ({stoppedCount ?? '—'}건)
            </button>
          </>
        }
      >
        <QueryState
          status={status(paperQuery)}
          hasData={paperQuery.data !== undefined}
          subject="모의투자 세션 목록"
          error={paperQuery.error}
          lastKnownAtMs={paperQuery.dataUpdatedAt || null}
          onRetry={retry(paperQuery)}
        >
          <Rows
            total={stoppedSessions.length}
            empty="삭제할 종료된 모의투자 세션이 없습니다."
            items={stoppedSessions.map((entry: PaperSessionOverviewDto) => ({
              key: entry.session.session_id,
              label: `${entry.strategy_name} · ${entry.session.session_id}`,
              disabled: off,
              onDelete: () => ask({ scope: 'paper', action: { kind: 'delete', entry } }),
            }))}
          />
        </QueryState>
      </Group>

      <Group
        title="전략"
        note="내가 만든 전략만 표시합니다. 기본 내장 전략은 지울 수 없습니다."
        actions={
          <button
            type="button"
            disabled={off || !unreferenced}
            onClick={() => ask({ scope: 'strategy', action: { kind: 'prune' }, runId: null })}
            className={rowButton}
          >
            미참조 전략·백테스트 정리 ({unreferenced ?? '—'}개)
          </button>
        }
      >
        <QueryState
          status={status(policiesQuery)}
          hasData={policiesQuery.data !== undefined}
          subject="전략 목록"
          error={policiesQuery.error}
          lastKnownAtMs={policiesQuery.dataUpdatedAt || null}
          onRetry={retry(policiesQuery)}
        >
          <Rows
            total={policies.length}
            empty="지울 수 있는 사용자 전략이 없습니다."
            items={policies.map((policy: PolicyOverviewEntry) => ({
              key: policy.policy_id,
              label: `${policy.name} · ${policy.policy_id}`,
              disabled: off,
              onDelete: () => ask({ scope: 'strategy', action: { kind: 'policy', policy }, runId: null }),
            }))}
          />
        </QueryState>
      </Group>

      <Group title="백테스트 기록">
        <QueryState
          status={status(runsQuery)}
          hasData={runsQuery.data !== undefined}
          subject="백테스트 기록"
          error={runsQuery.error}
          lastKnownAtMs={runsQuery.dataUpdatedAt || null}
          onRetry={retry(runsQuery)}
        >
          <Rows
            total={runs.length}
            empty="백테스트 기록이 없습니다."
            items={runs.map((entry) => ({
              key: entry.run_id,
              label: `${formatRunOptionLabel(entry, policyNameById)} · ${entry.run_id}`,
              disabled: off,
              onDelete: () => ask({ scope: 'strategy', action: { kind: 'run' }, runId: entry.run_id }),
            }))}
          />
        </QueryState>
      </Group>

      {copy ? (
        <ConfirmDialog
          open
          title={copy.title}
          description={copy.description}
          count={copy.count}
          countUnit={'countUnit' in copy ? copy.countUnit : '건'}
          confirmLabel={copy.confirmLabel}
          irreversible={'irreversible' in copy ? copy.irreversible : undefined}
          busy={busy}
          error={dialogError}
          onConfirm={() => void run()}
          onClose={() => setPending(null)}
        />
      ) : null}
    </section>
  );
});
