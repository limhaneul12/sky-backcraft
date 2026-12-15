import { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { useVirtualizer } from '@tanstack/react-virtual';
import {
  ChevronDown,
  ChevronRight,
  Download,
  FileText,
  Layers,
  RefreshCw,
  Search,
  Sparkles,
  Trash2,
} from 'lucide-react';
import type {
  CandleRecord,
  ChartMarkerDto,
  ChartOverlayPoint,
  EquityChartPoint,
  ModelResultSummary,
  PolicyHeader,
  PolicyOverviewEntry,
  PolicyOverviewPage,
  PolicyRevision,
  RunChartBundle,
  RunHistoryEntry,
} from '@/lib/contracts';
import { McpToolError } from '@/lib/api';
import {
  decimalSign,
  formatKrw,
  formatClock,
  formatPercentFromRatio,
  triggerCsvDownload,
} from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import {
  EmptyState,
  ErrorBanner,
  MoneyValue,
  OfflineGuardBanner,
  QtyValue,
  StatusBadge,
} from '@/components/ui/Primitives';
import { ResearchMultiPaneChart } from '@/components/ResearchMultiPaneChart';
import { ConfirmDialog } from '@/components/ui/ConfirmDialog';
import { DirectionValue } from '@/components/ui/DirectionValue';
import { EvidenceLine } from '@/components/ui/EvidenceLine';
import { OverflowMenu } from '@/components/ui/OverflowMenu';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

type OriginFilter = 'all' | 'user' | 'builtin';
type LedgerSection = 'fills' | 'orders' | 'episodes' | 'signals';

// Server bound for result_query ledger pages (1..=100); a larger limit is refused outright.
const LEDGER_PAGE_LIMIT = 100;

const STRATEGY_LABEL_KO: Record<string, string> = {
  S1: 'S1 변동성 돌파',
  S2: 'S2 돈치안 채널',
  S3: 'S3 RSI 눌림목',
  S4: 'S4 변동성 타겟팅',
  S5: 'S5 추세 밴드',
  BUY_AND_HOLD: '단순 보유 (Buy & Hold)',
  S1_COVERAGE_CONTROL: 'S1 커버리지 대조',
  RULES: 'AI 규칙 전략',
  OTHER: '사용자 전략',
};

const JOB_STATUS_KO: Record<string, string> = {
  COMPLETED: '완료',
  PARTIAL: '부분 완료',
  RUNNING: '실행 중',
  QUEUED: '대기',
  FAILED: '실패',
  CANCELLED: '취소',
  INTERRUPTED: '중단',
  BLOCKED: '차단',
};

const SIDE_KO: Record<string, string> = {
  BUY: '매수',
  BID: '매수',
  SELL: '매도',
  ASK: '매도',
};

const ORDER_STATUS_KO: Record<string, string> = {
  CREATED: '생성',
  PARTIALLY_FILLED: '부분 체결',
  FILLED: '체결 완료',
  CANCELLED: '취소됨',
  REJECTED: '거부됨',
  EXPIRED: '만료됨',
};

const ORDER_TYPE_KO: Record<string, string> = {
  MARKET: '시장가',
  PASSIVE_BUY_LIMIT: '지정가 매수',
};

const EPISODE_STATUS_KO: Record<string, string> = {
  OPEN: '보유 중',
  CLOSED: '청산 완료',
};

const SIGNAL_OUTCOME_KO: Record<string, string> = {
  EXECUTED: '체결',
  ADMITTED: '승인',
  ORDER_CREATED: '주문 생성',
  NO_OP: '유지',
  HOLD: '관망',
  BLOCKED: '차단',
  BLOCKED_RISK: '위험 차단',
  BLOCKED_DATA: '데이터 차단',
  BLOCKED_EVIDENCE: '근거 차단',
  REJECTED: '거부',
  EXPIRED: '만료',
};

function policyHeaderToOverview(header: PolicyHeader): PolicyOverviewEntry {
  return {
    policy_id: header.policy_id,
    name: header.name,
    description: '',
    origin: header.origin,
    family: header.family,
    head_revision_id: header.head.revision_id,
    revision_count: header.revision_count,
    created_at: header.created_at,
    indicators_summary: [],
    rules_summary:
      header.origin === 'BUILTIN'
        ? `기본 내장 전략 (${STRATEGY_LABEL_KO[header.family] ?? header.family})`
        : `리비전 ${header.revision_count}개`,
    run_count: 0,
    active_paper_count: 0,
    active_live_count: 0,
    referenced: header.origin === 'BUILTIN',
  };
}

function extractRowTimestamp(row: Record<string, unknown>, section: LedgerSection): string {
  const context =
    row.context && typeof row.context === 'object'
      ? (row.context as Record<string, unknown>)
      : null;
  const timing =
    row.timing && typeof row.timing === 'object'
      ? (row.timing as Record<string, unknown>)
      : null;

  if (section === 'fills') {
    const candidate =
      row.execution_time ??
      timing?.at ??
      timing?.accounting_at ??
      timing?.end ??
      context?.accounting_event_time ??
      row.timestamp;
    return typeof candidate === 'string' ? candidate : '';
  }
  if (section === 'orders') {
    const candidate =
      row.created_at ??
      row.effective_at ??
      context?.accounting_event_time ??
      row.execution_time ??
      row.timestamp;
    return typeof candidate === 'string' ? candidate : '';
  }
  if (section === 'episodes') {
    const candidate = row.opened_at ?? row.closed_at ?? row.exit_time ?? row.timestamp;
    return typeof candidate === 'string' ? candidate : '';
  }
  const candidate =
    row.signal_time ??
    row.decision_time ??
    row.decision_available_at ??
    context?.accounting_event_time ??
    row.timestamp;
  return typeof candidate === 'string' ? candidate : '';
}

function extractRowMarket(row: Record<string, unknown>, fallbackMarket: string): string {
  if (typeof row.market === 'string' && row.market) return row.market;
  const context =
    row.context && typeof row.context === 'object'
      ? (row.context as Record<string, unknown>)
      : null;
  if (typeof context?.market === 'string' && context.market) return context.market;
  return fallbackMarket || '—';
}

function formatSignalReasons(row: Record<string, unknown>): string {
  if (typeof row.reason === 'string' && row.reason) return row.reason;
  if (Array.isArray(row.reasons) && row.reasons.length > 0) {
    return row.reasons
      .map((item) => {
        if (typeof item === 'string') return item;
        if (item && typeof item === 'object') {
          const obj = item as Record<string, unknown>;
          return String(obj.label_ko ?? obj.code ?? obj.reason ?? '');
        }
        return String(item);
      })
      .filter(Boolean)
      .join(', ');
  }
  return '—';
}

function formatRunOptionLabel(
  run: RunHistoryEntry,
  policyNameById: Map<string, string>,
): string {
  const firstRef = run.policy_revisions?.[0];
  const policyLabel = firstRef ? policyNameById.get(firstRef.policy_id) : null;
  const statusLabel = JOB_STATUS_KO[run.status] ?? run.status;
  const dateLabel = formatClock(run.created_at);
  return policyLabel
    ? `${dateLabel} · ${policyLabel} (${statusLabel})`
    : `${dateLabel} · 모델 ${run.model_count}개 (${statusLabel})`;
}

function resolveModelStrategyName(
  model: ModelResultSummary,
  policyNameById: Map<string, string>,
): string {
  if (model.policy_ref?.policy_id) {
    const hit = policyNameById.get(model.policy_ref.policy_id);
    if (hit) return hit;
  }
  return STRATEGY_LABEL_KO[model.strategy] ?? model.strategy;
}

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

  const [searchQuery, setSearchQuery] = useState('');
  const [originFilter, setOriginFilter] = useState<OriginFilter>('all');
  const [selectedPolicyId, setSelectedPolicyId] = useState<string | null>(focusedPolicyId);
  const [selectedRunId, setSelectedRunId] = useState<string | null>(focusedRunId);
  const [selectedModelId, setSelectedModelId] = useState<string | null>(null);
  const [ledgerSection, setLedgerSection] = useState<LedgerSection>('fills');
  const [showEma, setShowEma] = useState(true);
  const [showMarkers, setShowMarkers] = useState(true);
  const [showDefinition, setShowDefinition] = useState(false);
  const [actionBusy, setActionBusy] = useState(false);
  const [actionError, setActionError] = useState<string | null>(null);
  // Tier T2: every delete names what goes and how many before it runs.
  const [confirm, setConfirm] = useState<
    { kind: 'prune' } | { kind: 'policy'; policy: PolicyOverviewEntry } | { kind: 'run' } | null
  >(null);

  const ledgerParentRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (focusedPolicyId) {
      setSelectedPolicyId(focusedPolicyId);
      setSelectedRunId(null);
      setSelectedModelId(null);
      setShowDefinition(false);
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
    queryFn: ({ signal }) => client!.historyQueryRuns(50, signal),
    enabled: Boolean(client),
    retry: false,
  });

  const runs = runsQuery.data?.items ?? [];

  const policiesQuery = useQuery<PolicyOverviewPage>({
    queryKey: ['policies-overview', client?.getBaseUrl()],
    queryFn: async ({ signal }) => {
      if (!client) {
        return { total_count: 0, unreferenced_user_count: 0, items: [] };
      }
      try {
        return await client.fetchPoliciesOverview(signal);
      } catch {
        const list = await client.policyQueryList(100, null, signal);
        const items = list.items.map(policyHeaderToOverview);
        return {
          total_count: list.total_count ?? items.length,
          unreferenced_user_count: items.filter((p) => p.origin === 'USER' && !p.referenced).length,
          items,
        };
      }
    },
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

  const selectedPolicy = useMemo(
    () => (selectedPolicyId ? policies.find((p) => p.policy_id === selectedPolicyId) ?? null : null),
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

  // 1-trip lazy full policy definition query when user opens "전략 정의 보기"
  const policyDefinitionQuery = useQuery<PolicyRevision | null>({
    queryKey: ['policy-detail', client?.getBaseUrl(), selectedPolicy?.policy_id, activeRunId],
    queryFn: async ({ signal }) => {
      if (!client || !selectedPolicy) return null;
      return client.fetchPolicyDetail(
        { policy_id: selectedPolicy.policy_id, run_id: activeRunId },
        signal,
      );
    },
    enabled: Boolean(client) && Boolean(selectedPolicy) && showDefinition,
    retry: false,
  });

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
    queryFn: async ({ signal }) => {
      if (!client || !activeRunId) return null;
      try {
        const bundle = await client.fetchRunChartBundle(
          {
            run_id: activeRunId,
            model_id: selectedModelId,
            preferred_policy_id: effectivePreferredPolicyId,
            max_points: 600,
          },
          signal,
        );
        if (bundle?.summary) {
          return bundle;
        }
        throw new McpToolError('Run chart bundle unavailable', {
          code: 'DESKTOP_HTTP_ERROR',
          httpStatus: 404,
        });
      } catch (err) {
        // Test-only fallback for mock clients that only mock MCP callTool
        if (err instanceof McpToolError && err.httpStatus === 404) {
          const summary = await client.resultQuerySummary(activeRunId, signal);
          return { summary, model_costs: null, equity_chart: null };
        }
        throw err;
      }
    },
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

  const ledgerQuery = useQuery({
    queryKey: [
      'result-ledger',
      client?.getBaseUrl(),
      activeRunId,
      activeModel?.model_id,
      ledgerSection,
    ],
    queryFn: ({ signal }) =>
      client!.resultQueryLedger(
        {
          run_id: activeRunId!,
          model_id: activeModel?.model_id ?? null,
          section: ledgerSection,
          limit: LEDGER_PAGE_LIMIT,
        },
        signal,
      ),
    enabled: Boolean(client) && Boolean(activeRunId) && Boolean(activeModel),
    staleTime: activeModel?.status === 'COMPLETED' ? 5 * 60_000 : 8_000,
    retry: false,
  });

  const ledgerRows = useMemo<Array<Record<string, unknown>>>(() => {
    const raw = ledgerQuery.data;
    if (!raw) return [];
    const candidate = raw.items ?? raw.records ?? raw.rows ?? raw[ledgerSection];
    return Array.isArray(candidate) ? (candidate as Array<Record<string, unknown>>) : [];
  }, [ledgerQuery.data, ledgerSection]);

  const rawTotal = ledgerQuery.data?.total_count;
  const ledgerTotal = typeof rawTotal === 'number' ? rawTotal : null;

  const rowVirtualizer = useVirtualizer({
    count: ledgerRows.length,
    getScrollElement: () => ledgerParentRef.current,
    estimateSize: () => 32,
    overscan: 12,
  });

  const equityPoints: EquityChartPoint[] = useMemo(() => {
    const chart = bundleQuery.data?.equity_chart;
    if (!chart) return [];
    return chart.records ?? chart.points ?? chart.marks ?? [];
  }, [bundleQuery.data]);

  const chartCandles: CandleRecord[] = useMemo(
    () => bundleQuery.data?.equity_chart?.candles ?? [],
    [bundleQuery.data],
  );

  const chartEma20: ChartOverlayPoint[] = useMemo(
    () => bundleQuery.data?.ema_20 ?? [],
    [bundleQuery.data],
  );

  const chartEma60: ChartOverlayPoint[] = useMemo(
    () => bundleQuery.data?.ema_60 ?? [],
    [bundleQuery.data],
  );

  const chartMarkers: ChartMarkerDto[] = useMemo(
    () => bundleQuery.data?.markers ?? [],
    [bundleQuery.data],
  );

  const netPnlDecimal =
    bundleQuery.data?.net_pnl ?? bundleQuery.data?.equity_chart?.net_pnl ?? null;
  const maxDrawdownRatio =
    bundleQuery.data?.max_drawdown_ratio ??
    bundleQuery.data?.equity_chart?.max_drawdown_ratio ??
    null;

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

  const userPolicyCount = policies.filter((p) => p.origin === 'USER').length;
  const builtinPolicyCount = policies.filter((p) => p.origin === 'BUILTIN').length;

  const handlePruneUnreferenced = async () => {
    setActionBusy(true);
    setActionError(null);
    try {
      const res = await client.pruneStorage({
        target: 'strategies_and_runs',
        keep_recent: 0,
        compact: false,
      });
      setSelectedRunId(null);
      setSelectedModelId(null);
      queryClient.removeQueries({ queryKey: ['run-chart-bundle'] });
      queryClient.removeQueries({ queryKey: ['result-ledger'] });
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['policies-overview'] }),
        queryClient.invalidateQueries({ queryKey: ['history-runs'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
      pushToast(
        `미참조 정리 완료: 전략 ${res.deleted_policies}건 · 백테스트 ${res.deleted_runs}건 삭제`,
        'ok',
      );
    } catch (err) {
      setActionError(err instanceof Error ? err.message : '미참조 전략·백테스트 정리 실패');
    } finally {
      setActionBusy(false);
    }
  };

  const handleDeletePolicy = async (policy: PolicyOverviewEntry) => {
    setActionBusy(true);
    setActionError(null);
    try {
      await client.deleteResource('policy', policy.policy_id);
      if (selectedPolicyId === policy.policy_id) {
        setSelectedPolicyId(null);
        setSelectedRunId(null);
        setSelectedModelId(null);
      }
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['policies-overview'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
      pushToast(`전략 삭제 완료: ${policy.name}`, 'ok');
    } catch (err) {
      setActionError(err instanceof Error ? err.message : '전략 삭제 실패');
    } finally {
      setActionBusy(false);
    }
  };

  const handleDeleteActiveRun = async () => {
    if (!activeRunId) return;
    setActionBusy(true);
    setActionError(null);
    try {
      await client.deleteResource('run', activeRunId);
      setSelectedRunId(null);
      setSelectedModelId(null);
      queryClient.removeQueries({ queryKey: ['run-chart-bundle', client.getBaseUrl(), activeRunId] });
      queryClient.removeQueries({ queryKey: ['result-ledger', client.getBaseUrl(), activeRunId] });
      await Promise.all([
        queryClient.invalidateQueries({ queryKey: ['history-runs'] }),
        queryClient.invalidateQueries({ queryKey: ['policies-overview'] }),
        queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
      ]);
      pushToast('선택한 백테스트 기록을 삭제했습니다.', 'ok');
    } catch (err) {
      setActionError(err instanceof Error ? err.message : '백테스트 삭제 실패');
    } finally {
      setActionBusy(false);
    }
  };

  const handleExportExactCsv = async () => {
    if (!activeModel || !summary) return;
    setActionBusy(true);
    setActionError(null);
    try {
      const res = await client.exportRunLedgerCsv({
        run_id: summary.run_id,
        model_id: activeModel.model_id,
        section: ledgerSection,
      });
      triggerCsvDownload(res.filename, res.csv);
      pushToast(`원본 Decimal CSV 내보내기 완료 (${res.row_count}행)`, 'ok');
    } catch (err) {
      setActionError(err instanceof Error ? err.message : '원본 Decimal CSV 내보내기 실패');
    } finally {
      setActionBusy(false);
    }
  };

  const handleRefreshAll = () => {
    setActionError(null);
    void Promise.all([
      policiesQuery.refetch(),
      runsQuery.refetch(),
      bundleQuery.refetch(),
      ledgerQuery.refetch(),
    ]);
    pushToast('전략 목록과 백테스트 결과를 새로고침했습니다.', 'info');
  };

  const handleInspectRunEvidence = () => {
    if (!summary) return;
    inspectEvidence(
      {
        kind: '백테스트 상세 원문',
        title: `${activeModel ? resolveModelStrategyName(activeModel, policyNameById) : '백테스트'} · ${activeModel?.market ?? ''}`,
        immutableIds: [
          { label: 'run_id', value: summary.run_id },
          { label: 'plan_id', value: summary.plan_id },
          ...(activeModel ? [{ label: 'model_id', value: activeModel.model_id }] : []),
        ],
        digests: [
          { label: 'input_digest', value: summary.input_digest },
          ...(summary.semantic_digest
            ? [{ label: 'semantic_digest', value: summary.semantic_digest }]
            : []),
        ],
        costBreakdown: bundleQuery.data?.model_costs
          ? [
              {
                label: '매수 거래대금',
                value: formatKrw(bundleQuery.data.model_costs.buy_notional, { decimals: 2 }),
                masked: true,
              },
              {
                label: '매도 거래대금',
                value: formatKrw(bundleQuery.data.model_costs.sell_notional, { decimals: 2 }),
                masked: true,
              },
              {
                label: '총 수수료',
                value: formatKrw(bundleQuery.data.model_costs.total_fees, { decimals: 2 }),
                masked: true,
              },
              {
                label: '가격 비용 귀속 (진단)',
                value: formatKrw(bundleQuery.data.model_costs.price_cost_attribution, {
                  decimals: 2,
                  signed: true,
                }),
                masked: true,
              },
            ]
          : undefined,
        rawJson: bundleQuery.data,
      },
      true,
    );
  };

  const handleInspectSelectedPolicy = () => {
    if (!selectedPolicy) return;
    inspectEvidence(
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

  const drawdownKnown = decimalSign(maxDrawdownRatio) !== 'unknown';
  const confirmCopy = (() => {
    if (!confirm) return null;
    if (confirm.kind === 'prune') {
      return {
        title: '미참조 전략과 백테스트를 정리',
        description:
          '어떤 모의투자·실투자도 쓰지 않는 사용자 전략과 그 백테스트 기록을 이 기기에서 지웁니다. 기본 내장 전략과 사용 중인 전략은 남습니다.',
        count: policiesQuery.data?.unreferenced_user_count ?? null,
        countUnit: '개 전략',
        confirmLabel: '미참조 전략·백테스트 삭제',
      };
    }
    if (confirm.kind === 'policy') {
      return {
        title: '전략 삭제',
        description: `${confirm.policy.name} · ${confirm.policy.policy_id}`,
        count: 1,
        countUnit: '개 전략',
        confirmLabel: '전략 1개 삭제',
      };
    }
    return {
      title: '선택한 백테스트 기록 삭제',
      description: activeRunId ?? undefined,
      count: 1,
      countUnit: '건',
      confirmLabel: '백테스트 1건 삭제',
    };
  })();
  const runConfirmed = async () => {
    const pending = confirm;
    if (!pending) return;
    if (pending.kind === 'prune') await handlePruneUnreferenced();
    else if (pending.kind === 'policy') await handleDeletePolicy(pending.policy);
    else await handleDeleteActiveRun();
    setConfirm(null);
  };

  return (
    <section className="flex-1 flex min-h-0 min-w-0 overflow-hidden text-body">
      {/* LEFT SIDEBAR: AI REGISTERED STRATEGIES */}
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
            <StatusBadge tone="muted">{policiesQuery.data ? `${policies.length}개` : '—'}</StatusBadge>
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
            {(
              [
                ['all', `전체 ${policiesQuery.data ? policies.length : '—'}`],
                ['user', `내 전략(USER) ${policiesQuery.data ? userPolicyCount : '—'}`],
                ['builtin', `기본 내장 ${policiesQuery.data ? builtinPolicyCount : '—'}`],
              ] as Array<[OriginFilter, string]>
            ).map(([filterKey, label]) => (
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
            onClick={() => setConfirm({ kind: 'prune' })}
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
            onClick={() => {
              setSelectedPolicyId(null);
              setSelectedRunId(null);
              setSelectedModelId(null);
              setShowDefinition(false);
            }}
            className="session-card w-full px-2.5 py-2 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] text-left flex items-center justify-between gap-2 transition-colors"
          >
            <span className="inline-flex items-center gap-1.5 font-semibold text-[var(--foreground)]">
              <Layers className="w-3.5 h-3.5 text-[var(--primary)]" />
              <span>전체 백테스트 보기</span>
            </span>
            <StatusBadge tone={selectedPolicyId === null ? 'info' : 'muted'}>
              {runsQuery.data ? `${runs.length}건` : '—'}
            </StatusBadge>
          </button>
        </div>

        {/* Strategy cards */}
        <div className="flex-1 min-h-0 overflow-y-auto scroll-thin p-2 space-y-2">
          {policiesStatus === 'loading' || (policiesStatus === 'error' && !policiesQuery.data) ? (
            <QueryState
              status={policiesStatus}
              subject="전략 목록"
              error={policiesQuery.error}
              onRetry={() => void policiesQuery.refetch()}
              skeletonRows={3}
            />
          ) : filteredPolicies.length === 0 ? (
            <div className="p-3 text-center text-[var(--muted-foreground)] leading-relaxed">
              {policies.length === 0
                ? '등록된 전략이 없습니다. AI 에이전트(MCP)에게 전략을 등록하도록 요청하세요.'
                : '검색 조건에 맞는 전략이 없습니다.'}
            </div>
          ) : (
            <>
              {policiesStatus === 'error' ? (
                <QueryState
                  status="error"
                  hasData
                  subject="전략 목록"
                  error={policiesQuery.error}
                  lastKnownAtMs={policiesQuery.dataUpdatedAt || null}
                  onRetry={() => void policiesQuery.refetch()}
                />
              ) : null}
              {filteredPolicies.map((policy) => {
              const isSelected = selectedPolicyId === policy.policy_id;
              const canDelete = policy.origin === 'USER' && !policy.referenced;
              return (
                <div
                  key={policy.policy_id}
                  data-selected={isSelected}
                  role="button"
                  tabIndex={0}
                  onClick={() => {
                    setSelectedPolicyId(policy.policy_id);
                    setSelectedRunId(null);
                    setSelectedModelId(null);
                    setShowDefinition(false);
                  }}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      setSelectedPolicyId(policy.policy_id);
                      setSelectedRunId(null);
                      setSelectedModelId(null);
                      setShowDefinition(false);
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
                          setConfirm({ kind: 'policy', policy });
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

                  {(policy.rules_summary || policy.description) ? (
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
            })}
            </>
          )}
        </div>
      </aside>

      {/* MAIN AREA: STRATEGY HEADER + BACKTEST RESULTS + MULTI-PANE CHART + LEDGER */}
      <div className="flex-1 flex flex-col min-w-0 min-h-0 overflow-hidden">
        {/* Strategy Summary & Run Selector Header */}
        <header className="shrink-0 px-4 py-2.5 bg-[var(--card)] border-b border-[var(--border)] space-y-2">
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div className="min-w-0 space-y-1">
              <div className="flex flex-wrap items-center gap-2">
                <h1 className="text-section font-semibold text-[var(--foreground)] truncate">
                  {selectedPolicy ? selectedPolicy.name : '전략 · 백테스트'}
                </h1>
                {selectedPolicy ? (
                  <>
                    <StatusBadge tone={selectedPolicy.origin === 'USER' ? 'info' : 'muted'} mono={false}>
                      {selectedPolicy.origin === 'USER' ? 'AI/사용자' : '기본 내장'}
                    </StatusBadge>
                    <StatusBadge tone={selectedPolicy.referenced ? 'ok' : 'muted'} mono={false}>
                      {selectedPolicy.referenced ? '사용 중' : '미참조'}
                    </StatusBadge>
                  </>
                ) : (
                  <StatusBadge tone="muted" mono={false}>
                    전체 백테스트 {runs.length}건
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
                  {selectedPolicy.description && selectedPolicy.description !== selectedPolicy.rules_summary ? (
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
                onClick={handleRefreshAll}
                className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption"
                title="새로고침"
              >
                <RefreshCw className="w-3 h-3" />
                <span>새로고침</span>
              </button>
            </div>
          </div>

          {/* Optional collapsible read-only Strategy Definition */}
          {selectedPolicy && showDefinition ? (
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
              {policyDefinitionQuery.isLoading || (policyDefinitionQuery.isError && !policyDefinitionQuery.data) ? (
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
          ) : null}

          {/* Run & Model Selector Bar */}
          <div className="flex flex-wrap items-center justify-between gap-2 pt-1 border-t border-[var(--border)]">
            <div className="flex flex-wrap items-center gap-1.5 min-w-0">
              <select
                value={activeRunId ?? ''}
                onChange={(e) => {
                  setSelectedRunId(e.target.value || null);
                  setSelectedModelId(null);
                }}
                className="h-7 px-2 rounded border border-[var(--border)] bg-[var(--background)] text-caption max-w-[300px]"
                aria-label="백테스트 실행 선택"
              >
                {visibleRuns.length === 0 ? (
                  <option value="">백테스트 기록 없음</option>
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
                  onChange={(e) => setSelectedModelId(e.target.value)}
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
                onClick={() => void handleExportExactCsv()}
                className="h-7 px-2.5 rounded border border-[var(--border)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption disabled:opacity-40"
              >
                <Download className="w-3 h-3" />
                <span>CSV 내보내기</span>
              </button>

              {activeRunId ? (
                <OverflowMenu
                  label="백테스트 관리"
                  items={[
                    {
                      label: '선택 백테스트 삭제…',
                      onSelect: () => setConfirm({ kind: 'run' }),
                      disabled: actionBusy,
                      danger: true,
                    },
                  ]}
                />
              ) : null}
            </div>
          </div>
        </header>

        {actionError ? (
          <div className="px-4 pt-3 shrink-0">
            <ErrorBanner message={actionError} />
          </div>
        ) : null}

        {/* Empty State or Backtest Dashboard */}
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
          <div className="flex-1 p-6">
            {runsStatus === 'loading' || (runsStatus === 'error' && !runsQuery.data) ? (
              <QueryState
                status={runsStatus}
                subject="백테스트 목록"
                error={runsQuery.error}
                onRetry={() => void runsQuery.refetch()}
              />
            ) : selectedPolicy && runs.length > 0 ? (
              <EmptyState
                title={`"${selectedPolicy.name}" 전략의 백테스트 기록이 아직 없습니다`}
                description="AI 에이전트(MCP)에게 이 전략으로 과거 데이터 백테스트를 실행하도록 요청하면 수익률 지표, 캔들·자산 차트, 체결 내역이 이곳에 자동으로 표시됩니다."
                action={
                  <button
                    type="button"
                    onClick={() => {
                      setSelectedPolicyId(null);
                      setSelectedRunId(null);
                      setSelectedModelId(null);
                    }}
                    className="h-7 px-3 rounded bg-[var(--primary)] text-[var(--primary-foreground)] font-medium"
                  >
                    전체 백테스트 보기 ({runs.length}건)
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
          <div className="flex-1 flex flex-col min-h-0 overflow-hidden">
            {/* 6-Card Exact Decimal KPI Strip */}
            <div
              aria-label="백테스트 핵심 성과 지표"
              className="shrink-0 grid grid-cols-2 md:grid-cols-6 border-b border-[var(--border)] bg-[var(--card)] divide-x divide-[var(--border)]"
            >
              <div className="px-3 py-2">
                <div className="text-caption text-[var(--muted-foreground)]">누적 수익률</div>
                <div className="mt-0.5">
                  <DirectionValue ratio={activeModel?.total_return_ratio} className="num-lg" />
                </div>
              </div>
              <div className="px-3 py-2">
                <div className="text-caption text-[var(--muted-foreground)]">최대 낙폭 (MDD)</div>
                <div className={`num-lg mt-0.5 ${drawdownKnown ? 'text-[var(--dir-down)]' : 'text-[var(--meta)]'}`}>
                  {drawdownKnown ? <span aria-hidden="true" className="mr-0.5">↓</span> : null}
                  {formatPercentFromRatio(maxDrawdownRatio)}
                </div>
              </div>
              <div className="px-3 py-2">
                <div className="text-caption text-[var(--muted-foreground)]">순손익 (Net PnL)</div>
                <div className="num-lg mt-0.5">
                  <MoneyValue value={netPnlDecimal} decimals={2} signed colored />
                </div>
              </div>
              <div className="px-3 py-2">
                <div className="text-caption text-[var(--muted-foreground)]">총 수수료</div>
                <div className="text-section font-medium mt-0.5">
                  <MoneyValue
                    value={bundleQuery.data?.model_costs?.total_fees ?? activeModel?.total_fees}
                    decimals={2}
                  />
                </div>
              </div>
              <div className="px-3 py-2">
                <div className="text-caption text-[var(--muted-foreground)]">체결 / 에피소드 수</div>
                <div className="num text-section font-medium mt-0.5">
                  {activeModel ? `${activeModel.fill_count}건 / ${activeModel.episode_count}회` : '—'}
                </div>
              </div>
              <div className="px-3 py-2">
                <div className="text-caption text-[var(--muted-foreground)]">승률</div>
                <div className="num text-section font-semibold mt-0.5">
                  {formatPercentFromRatio(activeModel?.win_rate)}
                </div>
                {activeModel?.closed_positions != null ? (
                  <div className="text-caption text-[var(--muted-foreground)] num">
                    종결 {activeModel.closed_positions}건
                  </div>
                ) : null}
              </div>
            </div>

            {/* Evidence and assumptions: which run produced this and what it was told. Fields the
                projection does not carry yet (B6 backtest provenance) show as missing, never guessed. */}
            <div className="shrink-0 px-4 py-2 border-b border-[var(--border)] bg-[var(--card)] space-y-0.5">
              <EvidenceLine
                fields={[
                  { label: '실행', value: summary?.run_id ?? null, mono: true },
                  { label: '모델', value: activeModel?.model_id ?? null, mono: true },
                  {
                    label: '정책',
                    value: activeModel?.policy_ref
                      ? `${activeModel.policy_ref.policy_id}@${activeModel.policy_ref.revision_id}`
                      : null,
                    mono: true,
                  },
                  { label: '계획', value: summary?.plan_id ?? null, mono: true },
                  {
                    label: '입력 digest',
                    value: summary?.input_digest ? summary.input_digest.slice(0, 12) : null,
                    title: summary?.input_digest,
                    mono: true,
                  },
                  { label: '실행 시각', at: activeRunEntry?.created_at ?? null },
                ]}
                receivedAt={bundleReceivedAt}
                stale={bundleQuery.isError}
              />
              <div
                aria-label="백테스트 가정"
                className="flex flex-wrap items-center gap-x-2 text-caption text-[var(--meta)]"
              >
                <span className="font-medium text-[var(--muted-foreground)]">가정</span>
                <EvidenceLine
                  fields={[
                    {
                      label: '초기 자본',
                      value: activeModel?.initial_cash
                        ? formatKrw(activeModel.initial_cash, { decimals: 2, masked: balanceMasked })
                        : null,
                    },
                    {
                      label: '비용 귀속 단위',
                      value: bundleQuery.data?.model_costs?.price_cost_attribution_unit ?? null,
                    },
                    // B6: fee rate, slippage model, fill assumption and data period are not in the
                    // result projection. They render as missing until the backend supplies them.
                    { label: '수수료율', value: null },
                    { label: '슬리피지', value: null },
                    { label: '체결 가정', value: null },
                    { label: '데이터 기간', value: null },
                  ]}
                />
              </div>
            </div>

            {/* Scrollable Multi-Pane Chart + Virtualized Ledger */}
            <div className="flex-1 min-h-0 overflow-y-auto scroll-thin p-3 space-y-3">
              {/* Interactive Multi-Pane Candle + Equity/Drawdown Chart */}
              <div className="space-y-2">
                <div className="flex flex-wrap items-center justify-between gap-2 px-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="font-semibold text-[var(--foreground)] num">
                      {activeModel?.market ?? '—'}
                    </span>
                    <span className="text-[var(--muted-foreground)]">·</span>
                    <span className="font-medium text-[var(--foreground)]">
                      {activeModel ? resolveModelStrategyName(activeModel, policyNameById) : '—'}
                    </span>
                    {bundleQuery.isLoading ? (
                      <StatusGlyph kind="progress" label="차트 조회 중" className="text-caption text-[var(--muted-foreground)]" />
                    ) : null}
                  </div>

                  <div className="flex flex-wrap items-center gap-3 text-caption text-[var(--muted-foreground)]">
                    <label className="inline-flex items-center gap-1 cursor-pointer">
                      <input
                        type="checkbox"
                        checked={showEma}
                        onChange={(e) => setShowEma(e.target.checked)}
                        className="accent-[var(--primary)]"
                      />
                      <span>EMA 20/60</span>
                    </label>
                    <label className="inline-flex items-center gap-1 cursor-pointer">
                      <input
                        type="checkbox"
                        checked={showMarkers}
                        onChange={(e) => setShowMarkers(e.target.checked)}
                        className="accent-[var(--primary)]"
                      />
                      <span>매매 타점 마커</span>
                    </label>
                    <button
                      type="button"
                      onClick={handleInspectRunEvidence}
                      className="px-2 py-0.5 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] text-[var(--foreground)]"
                    >
                      상세 원문 보기
                    </button>
                  </div>
                </div>

                <ResearchMultiPaneChart
                  candles={chartCandles}
                  equityPoints={equityPoints}
                  ema20={chartEma20}
                  ema60={chartEma60}
                  markers={chartMarkers}
                  showEma={showEma}
                  showMarkers={showMarkers}
                  theme={theme}
                />
              </div>

              {/* Virtualized Trade Ledger Table */}
              <div className="bg-[var(--card)] border border-[var(--border)] rounded overflow-hidden flex flex-col">
                <div className="px-3 py-1.5 bg-[var(--content)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
                  <div className="flex flex-wrap items-center gap-3">
                    {(
                      [
                        ['fills', '체결 내역 (fills)'],
                        ['orders', '주문 (orders)'],
                        ['episodes', '에피소드 (episodes)'],
                        ['signals', '시그널 · 차단 사유 (signals)'],
                      ] as Array<[LedgerSection, string]>
                    ).map(([sec, label]) => (
                      <button
                        key={sec}
                        type="button"
                        data-active={ledgerSection === sec}
                        onClick={() => setLedgerSection(sec)}
                        className="tab-btn pb-1 border-b-2 border-transparent text-[var(--muted-foreground)] hover:text-[var(--foreground)]"
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                  <span className="text-caption text-[var(--muted-foreground)] num">
                    {ledgerQuery.isError && ledgerQuery.data === undefined
                      ? '—'
                      : ledgerTotal !== null && ledgerTotal > ledgerRows.length
                        ? `${ledgerRows.length}/${ledgerTotal}건 (처음 ${ledgerRows.length}건만 표시)`
                        : `${ledgerRows.length}건`} · 행 클릭 시 상세 원문 표시
                  </span>
                </div>

                {/* Clean Korean Column Header */}
                <div className="px-3 h-7 bg-[var(--background)] border-b border-[var(--border)] flex items-center gap-2 text-caption font-medium text-[var(--muted-foreground)]">
                  {ledgerSection === 'fills' ? (
                    <>
                      <span className="w-32 shrink-0">체결 시각</span>
                      <span className="w-24 shrink-0">마켓</span>
                      <span className="w-16 shrink-0">방향</span>
                      <span className="w-28 shrink-0 text-right">체결가</span>
                      <span className="w-24 shrink-0 text-right">수량</span>
                      <span className="flex-1 text-right">거래대금</span>
                      <span className="w-24 shrink-0 text-right">수수료</span>
                    </>
                  ) : ledgerSection === 'orders' ? (
                    <>
                      <span className="w-32 shrink-0">생성 시각</span>
                      <span className="w-24 shrink-0">마켓</span>
                      <span className="w-16 shrink-0">방향</span>
                      <span className="w-24 shrink-0">유형</span>
                      <span className="w-28 shrink-0 text-right">요청 수량</span>
                      <span className="flex-1 text-right">상태</span>
                    </>
                  ) : ledgerSection === 'episodes' ? (
                    <>
                      <span className="w-32 shrink-0">진입 시각</span>
                      <span className="w-24 shrink-0">마켓</span>
                      <span className="w-20 shrink-0">상태</span>
                      <span className="w-28 shrink-0 text-right">매수 평단</span>
                      <span className="w-28 shrink-0 text-right">매도 평단</span>
                      <span className="w-24 shrink-0 text-right">수수료</span>
                      <span className="flex-1 text-right">순실현 손익</span>
                    </>
                  ) : (
                    <>
                      <span className="w-32 shrink-0">판단 시각</span>
                      <span className="w-24 shrink-0">마켓</span>
                      <span className="w-16 shrink-0">방향</span>
                      <span className="w-20 shrink-0 text-right">목표 비중</span>
                      <span className="w-24 shrink-0">결과</span>
                      <span className="flex-1">사유</span>
                    </>
                  )}
                </div>

                <div ref={ledgerParentRef} className="h-64 overflow-auto scroll-thin relative">
                  {ledgerQuery.isError && ledgerQuery.data !== undefined ? (
                    <div className="sticky top-0 z-10">
                      <QueryState
                        status="error"
                        hasData
                        subject="거래 원장"
                        error={ledgerQuery.error}
                        lastKnownAtMs={ledgerQuery.dataUpdatedAt || null}
                        onRetry={() => void ledgerQuery.refetch()}
                      />
                    </div>
                  ) : null}
                  {ledgerQuery.isLoading || (ledgerQuery.isError && ledgerQuery.data === undefined) ? (
                    <div className="p-2">
                      <QueryState
                        status={ledgerQuery.isError ? 'error' : 'loading'}
                        subject="거래 원장"
                        error={ledgerQuery.error}
                        onRetry={() => void ledgerQuery.refetch()}
                        skeletonRows={3}
                      />
                    </div>
                  ) : ledgerRows.length === 0 ? (
                    <div className="p-4 text-center text-[var(--muted-foreground)]">이 탭에 기록된 내역이 없습니다.</div>
                  ) : (
                    <div
                      style={{
                        height: `${rowVirtualizer.getTotalSize()}px`,
                        width: '100%',
                        position: 'relative',
                      }}
                    >
                      {rowVirtualizer.getVirtualItems().map((vRow) => {
                        const row = ledgerRows[vRow.index];
                        if (!row) return null;
                        const ts = extractRowTimestamp(row, ledgerSection);
                        const market = extractRowMarket(row, activeModel?.market ?? '');
                        const rowId = String(
                          row.fill_id ??
                            row.order_id ??
                            row.episode_id ??
                            row.signal_id ??
                            `row-${vRow.index}`,
                        );
                        return (
                          <button
                            key={vRow.key}
                            type="button"
                            onClick={() =>
                              inspectEvidence(
                                {
                                  kind: `백테스트 원장 · ${ledgerSection.toUpperCase()}`,
                                  title: `${market} · ${formatClock(ts)}`,
                                  immutableIds: [{ label: 'id', value: rowId }],
                                  rawJson: row,
                                },
                                true,
                              )
                            }
                            style={{
                              position: 'absolute',
                              top: 0,
                              left: 0,
                              width: '100%',
                              height: `${vRow.size}px`,
                              transform: `translateY(${vRow.start}px)`,
                            }}
                            className="px-3 flex items-center gap-2 border-b border-[var(--border)] hover:bg-[var(--content)] text-left text-caption"
                          >
                            {ledgerSection === 'fills' ? (
                              <>
                                <span className="w-32 shrink-0 num text-[var(--muted-foreground)] truncate">
                                  {formatClock(ts)}
                                </span>
                                <span className="w-24 shrink-0 num font-medium truncate">{market}</span>
                                <span className="w-16 shrink-0">
                                  <StatusBadge
                                    tone={
                                      String(row.side ?? '').toUpperCase() === 'BUY'
                                        ? 'ok'
                                        : String(row.side ?? '').toUpperCase() === 'SELL'
                                          ? 'err'
                                          : 'muted'
                                    }
                                    mono={false}
                                  >
                                    {SIDE_KO[String(row.side ?? '').toUpperCase()] ?? String(row.side ?? '—')}
                                  </StatusBadge>
                                </span>
                                <span className="w-28 shrink-0 text-right">
                                  <MoneyValue value={row.price as string | null} />
                                </span>
                                <span className="w-24 shrink-0 text-right">
                                  <QtyValue value={(row.qty ?? row.quantity) as string | null} maxDecimals={6} />
                                </span>
                                <span className="flex-1 text-right">
                                  <MoneyValue value={row.notional as string | null} />
                                </span>
                                <span className="w-24 shrink-0 text-right text-[var(--muted-foreground)]">
                                  <MoneyValue value={row.fee as string | null} decimals={2} />
                                </span>
                              </>
                            ) : ledgerSection === 'orders' ? (
                              <>
                                <span className="w-32 shrink-0 num text-[var(--muted-foreground)] truncate">
                                  {formatClock(ts)}
                                </span>
                                <span className="w-24 shrink-0 num font-medium truncate">{market}</span>
                                <span className="w-16 shrink-0">
                                  <StatusBadge
                                    tone={
                                      String(row.side ?? '').toUpperCase() === 'BUY'
                                        ? 'ok'
                                        : String(row.side ?? '').toUpperCase() === 'SELL'
                                          ? 'err'
                                          : 'muted'
                                    }
                                    mono={false}
                                  >
                                    {SIDE_KO[String(row.side ?? '').toUpperCase()] ?? String(row.side ?? '—')}
                                  </StatusBadge>
                                </span>
                                <span className="w-24 shrink-0 truncate text-[var(--muted-foreground)]">
                                  {ORDER_TYPE_KO[String(row.order_type ?? '').toUpperCase()] ??
                                    String(row.order_type ?? '—')}
                                </span>
                                <span className="w-28 shrink-0 text-right">
                                  <QtyValue value={(row.requested_qty ?? row.qty) as string | null} maxDecimals={6} />
                                </span>
                                <span className="flex-1 text-right">
                                  <StatusBadge
                                    tone={
                                      String(row.status ?? '').toUpperCase() === 'FILLED'
                                        ? 'ok'
                                        : String(row.status ?? '').toUpperCase() === 'REJECTED'
                                          ? 'err'
                                          : 'muted'
                                    }
                                    mono={false}
                                  >
                                    {ORDER_STATUS_KO[String(row.status ?? '').toUpperCase()] ??
                                      String(row.status ?? '—')}
                                  </StatusBadge>
                                </span>
                              </>
                            ) : ledgerSection === 'episodes' ? (
                              <>
                                <span className="w-32 shrink-0 num text-[var(--muted-foreground)] truncate">
                                  {formatClock(ts)}
                                </span>
                                <span className="w-24 shrink-0 num font-medium truncate">{market}</span>
                                <span className="w-20 shrink-0">
                                  <StatusBadge
                                    tone={String(row.status ?? '').toUpperCase() === 'CLOSED' ? 'ok' : 'info'}
                                    mono={false}
                                  >
                                    {EPISODE_STATUS_KO[String(row.status ?? '').toUpperCase()] ??
                                      String(row.status ?? '—')}
                                  </StatusBadge>
                                </span>
                                <span className="w-28 shrink-0 text-right">
                                  <MoneyValue value={row.buy_vwap as string | null} />
                                </span>
                                <span className="w-28 shrink-0 text-right">
                                  <MoneyValue value={row.sell_vwap as string | null} />
                                </span>
                                <span className="w-24 shrink-0 text-right text-[var(--muted-foreground)]">
                                  <MoneyValue value={(row.fees ?? row.fee) as string | null} decimals={2} />
                                </span>
                                <span className="flex-1 text-right">
                                  <MoneyValue
                                    value={(row.net_realized ?? row.net_pnl) as string | null}
                                    decimals={2}
                                    signed
                                    colored
                                  />
                                </span>
                              </>
                            ) : (
                              <>
                                <span className="w-32 shrink-0 num text-[var(--muted-foreground)] truncate">
                                  {formatClock(ts)}
                                </span>
                                <span className="w-24 shrink-0 num font-medium truncate">{market}</span>
                                <span className="w-16 shrink-0">
                                  {row.intended_side ? (
                                    <StatusBadge
                                      tone={
                                        String(row.intended_side).toUpperCase() === 'BUY'
                                          ? 'ok'
                                          : 'err'
                                      }
                                      mono={false}
                                    >
                                      {SIDE_KO[String(row.intended_side).toUpperCase()] ??
                                        String(row.intended_side)}
                                    </StatusBadge>
                                  ) : (
                                    <span className="text-[var(--muted-foreground)]">—</span>
                                  )}
                                </span>
                                <span className="w-20 shrink-0 text-right num">
                                  {formatPercentFromRatio(
                                    (row.constrained_target_weight ?? row.target_weight) as string | null,
                                    { decimals: 1 },
                                  )}
                                </span>
                                <span className="w-24 shrink-0">
                                  <StatusBadge
                                    tone={
                                      String(row.outcome ?? '').toUpperCase() === 'EXECUTED' ||
                                      String(row.outcome ?? '').toUpperCase() === 'ADMITTED'
                                        ? 'ok'
                                        : String(row.outcome ?? '').toUpperCase().includes('BLOCK') ||
                                            String(row.outcome ?? '').toUpperCase() === 'REJECTED'
                                          ? 'warn'
                                          : 'muted'
                                    }
                                    mono={false}
                                  >
                                    {SIGNAL_OUTCOME_KO[String(row.outcome ?? '').toUpperCase()] ??
                                      String(row.outcome ?? '—')}
                                  </StatusBadge>
                                </span>
                                <span className="flex-1 truncate text-[var(--muted-foreground)]">
                                  {formatSignalReasons(row)}
                                </span>
                              </>
                            )}
                          </button>
                        );
                      })}
                    </div>
                  )}
                </div>
              </div>
            </div>
          </div>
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
