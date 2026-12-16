import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import type {
  ModelResultSummary,
  PolicyOverviewEntry,
  PolicyOverviewPage,
  RunChartBundle,
} from '@/lib/contracts';
import { triggerCsvDownload } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { EmptyState, ErrorBanner, OfflineGuardBanner } from '@/components/ui/Primitives';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import {
  buildRunEvidencePayload,
  buildStrategyConfirmCopy,
  executeStrategyConfirmAction,
  fetchPoliciesOverviewWithFallback,
  fetchRunChartBundleWithFallback,
  strategyConfirmErrorFallback,
  type LedgerSection,
  type StrategyConfirmAction,
} from './strategy/strategyWorkspaceModel';
import { PolicyCatalogRail } from './strategy/PolicyCatalogRail';
import { StrategyWorkspaceHeader } from './strategy/StrategyWorkspaceHeader';
import { BacktestSummaryAndChart } from './strategy/BacktestSummaryAndChart';
import { RunLedgerSectionPanel } from './strategy/RunLedgerSectionPanel';

export function StrategyBacktestWorkspace() {
  const {
    client,
    theme,
    focusedRunId,
    setFocusedRunId,
    focusedPolicyId,
    setFocusedPolicyId,
    inspectEvidence,
    pushToast,
    balanceMasked,
  } = useWorkbench();
  const queryClient = useQueryClient();

  const [selectedPolicyId, setSelectedPolicyId] = useState<string | null>(focusedPolicyId);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(focusedRunId);
  const [selectedModelId, setSelectedModelId] = useState<string | null>(null);
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  // Tier T2: every delete names what goes and how many before it runs.
  const [confirm, setConfirm] = useState<StrategyConfirmAction | null>(null);
  const ledgerSectionRef = useRef<LedgerSection>('fills');

  useEffect(() => {
    if (focusedPolicyId) {
      setSelectedPolicyId(focusedPolicyId);
      setSelectedRunId(null);
      setSelectedModelId(null);
      setFocusedPolicyId(null);
    }
  }, [focusedPolicyId, setFocusedPolicyId]);

  useEffect(() => {
    if (focusedRunId) {
      setSelectedPolicyId(null);
      setSelectedRunId(focusedRunId);
      setSelectedModelId(null);
      setFocusedRunId(null);
    }
  }, [focusedRunId, setFocusedRunId]);

  const runsQuery = useQuery({
    queryKey: ['history-runs', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) {
        throw new Error('MCP client unavailable');
      }
      return client.historyQueryRuns(50, signal);
    },
    enabled: Boolean(client),
    retry: false,
  });

  const runs = runsQuery.data?.items ?? [];

  const policiesQuery = useQuery<PolicyOverviewPage>({
    queryKey: ['policies-overview', client?.getBaseUrl()],
    queryFn: ({ signal }) =>
      client
        ? fetchPoliciesOverviewWithFallback(client, signal)
        : Promise.resolve({ total_count: 0, unreferenced_user_count: 0, items: [] }),
    enabled: Boolean(client),
    retry: false,
  });

  const policies = policiesQuery.data?.items ?? [];

  const policyNameById = useMemo(() => {
    const map = new Map<string, string>();
    for (const p of policies) {
      map.set(p.policy_id, p.name);
    }
    return map;
  }, [policies]);

  const selectedPolicy = useMemo(
    () => (selectedPolicyId ? (policies.find((p) => p.policy_id === selectedPolicyId) ?? null) : null),
    [policies, selectedPolicyId],
  );

  const visibleRuns = useMemo(() => {
    if (!selectedPolicyId) return runs;
    return runs.filter((r) =>
      (r.policy_revisions ?? []).some((ref) => ref.policy_id === selectedPolicyId),
    );
  }, [runs, selectedPolicyId]);

  const activeRunId = useMemo(() => {
    if (selectedRunId && visibleRuns.some((r) => r.run_id === selectedRunId)) {
      return selectedRunId;
    }
    return visibleRuns[0]?.run_id ?? null;
  }, [selectedRunId, visibleRuns]);

  const effectivePreferredPolicyId = selectedModelId ? null : selectedPolicyId;

  // 1-trip Desktop Fast Batch route (summary + costs + equity + EMA 20/60 + markers + Net PnL + MDD)
  const bundleQuery = useQuery<RunChartBundle | null>({
    queryKey: [
      'run-chart-bundle',
      client?.getBaseUrl(),
      activeRunId,
      selectedModelId,
      effectivePreferredPolicyId,
    ],
    queryFn: ({ signal }) =>
      client && activeRunId
        ? fetchRunChartBundleWithFallback(
            client,
            {
              run_id: activeRunId,
              model_id: selectedModelId,
              preferred_policy_id: effectivePreferredPolicyId,
            },
            signal,
          )
        : Promise.resolve(null),
    enabled: Boolean(client) && Boolean(activeRunId),
    staleTime: (query) =>
      query.state.data?.summary?.state === 'COMPLETED' ? 5 * 60_000 : 8_000,
    retry: false,
  });

  const summary = bundleQuery.data?.summary ?? null;
  const activeModel = useMemo<ModelResultSummary | null>(() => {
    if (!summary || summary.models.length === 0) return null;
    const serverSelectedId = bundleQuery.data?.selected_model_id ?? selectedModelId;
    if (serverSelectedId) {
      const hit = summary.models.find((m) => m.model_id === serverSelectedId);
      if (hit) return hit;
    }
    return summary.models[0] ?? null;
  }, [bundleQuery.data?.selected_model_id, selectedModelId, summary]);

  const handleSelectAllRuns = useCallback(() => {
    setSelectedPolicyId(null);
    setSelectedRunId(null);
    setSelectedModelId(null);
  }, []);

  const handleSelectPolicy = useCallback((policyId: string) => {
    setSelectedPolicyId(policyId);
    setSelectedRunId(null);
    setSelectedModelId(null);
  }, []);

  const handleSelectRun = useCallback((runId: string | null) => {
    setSelectedRunId(runId);
    setSelectedModelId(null);
  }, []);

  const handleSelectModel = useCallback((modelId: string) => {
    setSelectedModelId(modelId);
  }, []);

  const handleRequestPrune = useCallback(() => setConfirm({ kind: 'prune' }), []);
  const handleRequestDeleteRun = useCallback(() => setConfirm({ kind: 'run' }), []);
  const handleRequestDeletePolicy = useCallback((policy: PolicyOverviewEntry) => {
    setConfirm({ kind: 'policy', policy });
  }, []);
  const handleRetryPolicies = useCallback(() => {
    void policiesQuery.refetch();
  }, [policiesQuery]);
  const handleLedgerSectionChange = useCallback((section: LedgerSection) => {
    ledgerSectionRef.current = section;
  }, []);

  const handleInspectRunEvidence = useCallback(() => {
    if (!bundleQuery.data) return;
    const payload = buildRunEvidencePayload(bundleQuery.data, activeModel, policyNameById);
    if (payload) inspectEvidence(payload, true);
  }, [activeModel, bundleQuery.data, inspectEvidence, policyNameById]);

  const handleRefreshAll = useCallback(() => {
    if (!client) return;
    setActionError(null);
    void Promise.all([
      policiesQuery.refetch(),
      runsQuery.refetch(),
      bundleQuery.refetch(),
      queryClient.refetchQueries({
        queryKey: ['result-ledger', client.getBaseUrl(), activeRunId, activeModel?.model_id],
      }),
    ]);
    pushToast('전략 목록과 백테스트 결과를 새로고침했습니다.', 'info');
  }, [activeModel?.model_id, activeRunId, bundleQuery, client, policiesQuery, pushToast, queryClient, runsQuery]);

  const handleExportExactCsv = useCallback(async () => {
    if (!client || !activeModel || !summary) return;
    setActionBusy(true);
    setActionError(null);
    try {
      const res = await client.exportRunLedgerCsv({
        run_id: summary.run_id,
        model_id: activeModel.model_id,
        section: ledgerSectionRef.current,
      });
      triggerCsvDownload(res.filename, res.csv);
      pushToast(`원본 Decimal CSV 내보내기 완료 (${res.row_count}행)`, 'ok');
    } catch (err) {
      setActionError(err instanceof Error ? err.message : '원본 Decimal CSV 내보내기 실패');
    } finally {
      setActionBusy(false);
    }
  }, [activeModel, client, pushToast, summary]);

  const policiesStatus = deriveQueryStatus({
    isPending: policiesQuery.isPending,
    isError: policiesQuery.isError,
    hasData: policiesQuery.data !== undefined,
    isEmpty: policies.length === 0,
  });
  const runsStatus = deriveQueryStatus({
    isPending: runsQuery.isPending,
    isError: runsQuery.isError,
    hasData: runsQuery.data !== undefined,
    isEmpty: runs.length === 0,
  });
  const bundleFailed = bundleQuery.isError && !bundleQuery.data;
  const bundleReceivedAt =
    bundleQuery.dataUpdatedAt > 0 ? new Date(bundleQuery.dataUpdatedAt).toISOString() : null;
  const activeRunEntry = runs.find((r) => r.run_id === activeRunId) ?? null;

  if (!client) {
    return <OfflineGuardBanner workspaceTitle="전략 · 백테스트" />;
  }

  const runConfirmed = async () => {
    const pending = confirm;
    if (!pending) return;
    setActionBusy(true);
    setActionError(null);
    try {
      const { toastMessage } = await executeStrategyConfirmAction({
        pending,
        client,
        queryClient,
        selectedPolicyId,
        activeRunId,
        onClearPolicySelection: handleSelectAllRuns,
        onClearRunSelection: () => {
          setSelectedRunId(null);
          setSelectedModelId(null);
        },
      });
      if (toastMessage) pushToast(toastMessage, 'ok');
    } catch (err) {
      setActionError(
        err instanceof Error ? err.message : strategyConfirmErrorFallback(pending.kind),
      );
    } finally {
      setActionBusy(false);
      setConfirm(null);
    }
  };

  const confirmCopy = buildStrategyConfirmCopy(
    confirm,
    policiesQuery.data?.unreferenced_user_count ?? null,
    activeRunId,
  );

  return (
    <section className="flex-1 flex min-h-0 min-w-0 overflow-hidden text-body">
      <PolicyCatalogRail
        policies={policies}
        policiesLoaded={policiesQuery.data !== undefined}
        policiesStatus={policiesStatus}
        policiesError={policiesQuery.error}
        policiesDataUpdatedAt={policiesQuery.dataUpdatedAt}
        onRetryPolicies={handleRetryPolicies}
        runsLoaded={runsQuery.data !== undefined}
        runsCount={runs.length}
        selectedPolicyId={selectedPolicyId}
        actionBusy={actionBusy}
        onSelectAllRuns={handleSelectAllRuns}
        onSelectPolicy={handleSelectPolicy}
        onRequestPrune={handleRequestPrune}
        onRequestDeletePolicy={handleRequestDeletePolicy}
      />

      <div className="flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden">
        <StrategyWorkspaceHeader
          client={client}
          selectedPolicy={selectedPolicy}
          totalRunsCount={runs.length}
          visibleRuns={visibleRuns}
          activeRunId={activeRunId}
          summary={summary}
          activeModel={activeModel}
          policyNameById={policyNameById}
          actionBusy={actionBusy}
          onSelectRun={handleSelectRun}
          onSelectModel={handleSelectModel}
          onRefreshAll={handleRefreshAll}
          onExportCsv={() => void handleExportExactCsv()}
          onRequestDeleteRun={handleRequestDeleteRun}
          onInspectEvidence={inspectEvidence}
        />

        {actionError ? (
          <div className="px-4 pt-3 shrink-0">
            <ErrorBanner message={actionError} />
          </div>
        ) : null}

        {runsStatus === 'error' && runsQuery.data ? (
          <div className="shrink-0 px-4 pt-3">
            <QueryState
              status="error"
              hasData
              subject="백테스트 목록"
              error={runsQuery.error}
              lastKnownAtMs={runsQuery.dataUpdatedAt || null}
              onRetry={() => void runsQuery.refetch()}
            />
          </div>
        ) : null}

        {!activeRunId ? (
          <StrategyNoRunView
            runsStatus={runsStatus}
            hasRunsData={Boolean(runsQuery.data)}
            runsError={runsQuery.error}
            runsCount={runs.length}
            selectedPolicy={selectedPolicy}
            onRetryRuns={() => void runsQuery.refetch()}
            onSelectAllRuns={handleSelectAllRuns}
          />
        ) : bundleFailed ? (
          <div className="flex-1 p-6">
            <QueryState
              status="error"
              subject="백테스트 결과"
              error={bundleQuery.error}
              onRetry={() => void bundleQuery.refetch()}
            />
          </div>
        ) : (
          <BacktestSummaryAndChart
            bundle={bundleQuery.data ?? null}
            bundleLoading={bundleQuery.isLoading}
            bundleError={bundleQuery.isError}
            bundleReceivedAt={bundleReceivedAt}
            activeModel={activeModel}
            activeRunEntry={activeRunEntry}
            policyNameById={policyNameById}
            balanceMasked={balanceMasked}
            theme={theme}
            onInspectRunEvidence={handleInspectRunEvidence}
          >
            <RunLedgerSectionPanel
              client={client}
              activeRunId={activeRunId}
              activeModel={activeModel}
              onSectionChange={handleLedgerSectionChange}
              onInspectEvidence={inspectEvidence}
            />
          </BacktestSummaryAndChart>
        )}
      </div>

      {confirmCopy ? (
        <ConfirmDialog
          open
          title={confirmCopy.title}
          description={confirmCopy.description}
          count={confirmCopy.count}
          countUnit={confirmCopy.countUnit}
          confirmLabel={confirmCopy.confirmLabel}
          busy={actionBusy}
          onConfirm={() => void runConfirmed()}
          onClose={() => setConfirm(null)}
        />
      ) : null}
    </section>
  );
}

function StrategyNoRunView({
  runsStatus,
  hasRunsData,
  runsError,
  runsCount,
  selectedPolicy,
  onRetryRuns,
  onSelectAllRuns,
}: {
  runsStatus: ReturnType<typeof deriveQueryStatus>;
  hasRunsData: boolean;
  runsError: unknown;
  runsCount: number;
  selectedPolicy: PolicyOverviewEntry | null;
  onRetryRuns: () => void;
  onSelectAllRuns: () => void;
}) {
  return (
    <div className="flex-1 p-6">
      {runsStatus === 'loading' || (runsStatus === 'error' && !hasRunsData) ? (
        <QueryState
          status={runsStatus}
          subject="백테스트 목록"
          error={runsError}
          onRetry={onRetryRuns}
        />
      ) : selectedPolicy && runsCount > 0 ? (
        <EmptyState
          title={`"${selectedPolicy.name}" 전략의 백테스트 기록이 아직 없습니다`}
          description="AI 에이전트(MCP)에게 이 전략으로 과거 데이터 백테스트를 실행하도록 요청하면 수익률 지표, 캔들·자산 차트, 체결 내역이 이곳에 자동으로 표시됩니다."
          action={
            <button
              type="button"
              onClick={onSelectAllRuns}
              className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-medium"
            >
              전체 백테스트 보기 ({runsCount}건)
            </button>
          }
        />
      ) : (
        <EmptyState
          title="완료된 백테스트 결과가 아직 없습니다"
          description="AI 에이전트(MCP)가 전략을 설계하고 과거 업비트 캔들로 백테스트를 실행하면, 수익률·최대 낙폭·매매 타점 차트와 체결 내역이 이곳에 자동으로 표시됩니다."
        />
      )}
    </div>
  );
}
