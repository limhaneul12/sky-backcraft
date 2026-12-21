import type { QueryClient } from '@tanstack/react-query';
import { McpToolError, type McpDesktopClient } from '@/lib/api';
import type {
  ModelResultSummary,
  PolicyHeader,
  PolicyOverviewEntry,
  PolicyOverviewPage,
  RunChartBundle,
  RunHistoryEntry,
} from '@/lib/contracts';
import { formatClock, formatKrw, type DecimalInput } from '@/lib/decimal';
import type { EvidenceRecord } from '@/state/workbench';

export type OriginFilter = 'all' | 'user' | 'builtin';
export type LedgerSection = 'fills' | 'orders' | 'episodes' | 'signals';

export type StrategyConfirmAction =
  | { kind: 'prune' }
  | { kind: 'policy'; policy: PolicyOverviewEntry }
  | { kind: 'run' };

export interface StrategyConfirmCopy {
  title: string;
  description?: string;
  count: number | null;
  countUnit: string;
  confirmLabel: string;
}

// Server bound for result_query ledger pages (1..=100); a larger limit is refused outright.
export const LEDGER_PAGE_LIMIT = 100;

export const STRATEGY_LABEL_KO: Record<string, string> = {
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

export const JOB_STATUS_KO: Record<string, string> = {
  COMPLETED: '완료',
  PARTIAL: '부분 완료',
  RUNNING: '실행 중',
  QUEUED: '대기',
  FAILED: '실패',
  CANCELLED: '취소',
  INTERRUPTED: '중단',
  BLOCKED: '차단',
};

export const SIDE_KO: Record<string, string> = {
  BUY: '매수',
  BID: '매수',
  SELL: '매도',
  ASK: '매도',
};

export const ORDER_STATUS_KO: Record<string, string> = {
  CREATED: '생성',
  PARTIALLY_FILLED: '부분 체결',
  FILLED: '체결 완료',
  CANCELLED: '취소됨',
  REJECTED: '거부됨',
  EXPIRED: '만료됨',
};

export const ORDER_TYPE_KO: Record<string, string> = {
  MARKET: '시장가',
  PASSIVE_BUY_LIMIT: '지정가 매수',
  PASSIVE_SELL_LIMIT: '지정가 매도',
};

export const EPISODE_STATUS_KO: Record<string, string> = {
  OPEN: '보유 중',
  CLOSED: '청산 완료',
};

/** Every `SignalOutcome` variant in crates/backcraft-contracts/src/ledger.rs. */
export const SIGNAL_OUTCOME_KO: Record<string, string> = {
  EXECUTED: '체결',
  NO_ACTION: '조치 없음',
  CAPITAL_BLOCKED: '자금 차단',
  RULE_BLOCKED: '규칙 차단',
  EVIDENCE_UNAVAILABLE: '근거 없음',
  ORDER_UNFILLED: '미체결',
  SIGNAL_EXPIRED: '신호 만료',
};

/** A code this client does not know reads as unknown, never as a guess. The raw code goes in the title. */
export function signalOutcomeLabel(code: unknown): { text: string; known: boolean } {
  const upper = String(code ?? '').toUpperCase();
  const text = SIGNAL_OUTCOME_KO[upper];
  return text ? { text, known: true } : { text: '결과 미상', known: false };
}

/** Every `ReasonCode` variant in the same file, worded from its name and doc comment. */
export const SIGNAL_REASON_KO: Record<string, string> = {
  START_FROM_CASH: '현금에서 시작',
  BAND_ENTRY: '밴드 진입',
  BAND_EXIT: '밴드 청산',
  BREAKOUT: '상향 돌파',
  BREAKDOWN: '하향 이탈',
  HOLD_STATE: '보유 상태 유지',
  TREND_PULLBACK_ENTRY: '추세 눌림 진입',
  TREND_INVALIDATED: '추세 무효화',
  RSI_RECOVERY: 'RSI 회복',
  HOLDING_TIMEOUT: '보유 시간 초과',
  EVIDENCE_UNAVAILABLE: '근거 없음',
  EVIDENCE_OVERLAY: '근거 오버레이',
  REBALANCE_BAND: '리밸런스 밴드',
  NO_ACTION: '조치 없음',
  CAPITAL_BLOCKED: '자금 차단',
  RULE_BLOCKED: '규칙 차단',
  QUANTITY_ROUNDED_TO_ZERO: '수량이 0으로 반올림됨',
  SIGNAL_EXPIRED: '신호 만료',
  WOULD_TAKE_OR_UNKNOWN: '체결 가능 또는 불명',
  PASSIVE_NOT_PENETRATED: '지정가 호가 미관통',
  PASSIVE_PARTIAL: '지정가 부분 체결',
  PASSIVE_REMAINDER_CANCELLED: '지정가 잔량 취소',
  MARKET_FILLED: '시장가 체결',
  VOLUME_CAP: '거래량 상한',
  TERMINAL_MARK: '종료 시점 평가',
  ARTIFICIAL_TERMINAL_EXIT: '종료 시점 인위 청산',
  CANCELLED: '취소',
  POLICY_RULE: '정책 규칙',
  POLICY_FALLBACK: '정책 기본 동작',
  PROTECTION_STOP_LOSS: '손절 보호',
  PROTECTION_TAKE_PROFIT: '익절 보호',
  PROTECTION_TRAILING_STOP: '트레일링 스톱 보호',
  REENTRY_COOLDOWN: '손절 뒤 재진입 대기 시간 중 진입 보류',
  OUTSIDE_ACTIVE_WINDOW: '활동 시간 밖이라 보류',
};

/** The reason codes of a signal row as the server sent them. */
export function signalReasonCodes(row: Record<string, unknown>): string[] {
  if (typeof row.reason === 'string' && row.reason) return [row.reason];
  if (!Array.isArray(row.reasons)) return [];
  return row.reasons
    .map((item) => {
      if (typeof item === 'string') return item;
      const obj = asRecord(item);
      return obj ? String(obj.code ?? obj.reason ?? obj.label_ko ?? '') : String(item);
    })
    .filter(Boolean);
}

/** Known codes in Korean, unknown ones as the code itself. */
export function formatSignalReasons(row: Record<string, unknown>): string {
  const codes = signalReasonCodes(row);
  return codes.length === 0 ? '—' : codes.map((code) => SIGNAL_REASON_KO[code] ?? code).join(', ');
}

/** Why a ledger page stopped short, in one sentence. An unknown reason is shown as the server sent it. */
export function ledgerTruncationSentence(reason: string | null | undefined): string | null {
  if (!reason) return null;
  if (reason === 'LIMIT') return `한 번에 ${LEDGER_PAGE_LIMIT}건까지만 불러오기 때문에 일부만 표시합니다.`;
  if (reason.includes('BYTE_BUDGET')) return '응답 크기 한도를 넘지 않도록 서버가 일부만 보냈습니다.';
  return `서버가 일부만 보냈습니다 (${reason}).`;
}

/** A long id keeps its head and its distinguishing tail. The full id belongs in the title. */
export function middleEllipsis(id: string, head = 6, tail = 7): string {
  return id.length <= head + tail + 1 ? id : `${id.slice(0, head)}…${id.slice(-tail)}`;
}

export function asRecord(value: unknown): Record<string, unknown> | null {
  return value && typeof value === 'object' ? (value as Record<string, unknown>) : null;
}

export function asDecimalInput(value: unknown): DecimalInput {
  return typeof value === 'string' || typeof value === 'number' ? value : null;
}

export function policyHeaderToOverview(header: PolicyHeader): PolicyOverviewEntry {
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

export function extractRowTimestamp(row: Record<string, unknown>, section: LedgerSection): string {
  const context = asRecord(row.context);
  const timing = asRecord(row.timing);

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

export function extractRowMarket(row: Record<string, unknown>, fallbackMarket: string): string {
  if (typeof row.market === 'string' && row.market) return row.market;
  const context = asRecord(row.context);
  if (typeof context?.market === 'string' && context.market) return context.market;
  return fallbackMarket || '—';
}

export function formatRunOptionLabel(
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

export function resolveModelStrategyName(
  model: ModelResultSummary,
  policyNameById: Map<string, string>,
): string {
  if (model.policy_ref?.policy_id) {
    const hit = policyNameById.get(model.policy_ref.policy_id);
    if (hit) return hit;
  }
  return STRATEGY_LABEL_KO[model.strategy] ?? model.strategy;
}

export function buildStrategyConfirmCopy(
  confirm: StrategyConfirmAction | null,
  unreferencedUserCount: number | null,
  activeRunId: string | null,
): StrategyConfirmCopy | null {
  if (!confirm) return null;
  if (confirm.kind === 'prune') {
    return {
      title: '미참조 전략과 백테스트를 정리',
      description:
        '어떤 모의투자·실거래도 쓰지 않는 사용자 전략과 그 백테스트 기록을 이 기기에서 지웁니다. 기본 내장 전략과 사용 중인 전략은 남습니다.',
      count: unreferencedUserCount,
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
}

export function buildRunEvidencePayload(
  bundle: RunChartBundle,
  activeModel: ModelResultSummary | null,
  policyNameById: Map<string, string>,
): EvidenceRecord | null {
  const summary = bundle.summary;
  if (!summary) return null;
  return {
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
    costBreakdown: bundle.model_costs
      ? [
          {
            label: '매수 거래대금',
            value: formatKrw(bundle.model_costs.buy_notional, { decimals: 2 }),
            masked: true,
          },
          {
            label: '매도 거래대금',
            value: formatKrw(bundle.model_costs.sell_notional, { decimals: 2 }),
            masked: true,
          },
          {
            label: '총 수수료',
            value: formatKrw(bundle.model_costs.total_fees, { decimals: 2 }),
            masked: true,
          },
          {
            label: '가격 비용 귀속 (진단)',
            value: formatKrw(bundle.model_costs.price_cost_attribution, {
              decimals: 2,
              signed: true,
            }),
            masked: true,
          },
        ]
      : undefined,
    rawJson: bundle,
  };
}

export async function executeStrategyConfirmAction(params: {
  pending: StrategyConfirmAction;
  client: McpDesktopClient;
  queryClient: QueryClient;
  selectedPolicyId: string | null;
  activeRunId: string | null;
  onClearPolicySelection: () => void;
  onClearRunSelection: () => void;
}): Promise<{ toastMessage: string | null }> {
  const { pending, client, queryClient, selectedPolicyId, activeRunId } = params;
  if (pending.kind === 'prune') {
    const res = await client.pruneStorage({
      target: 'strategies_and_runs',
      keep_recent: 0,
      compact: false,
    });
    params.onClearRunSelection();
    queryClient.removeQueries({ queryKey: ['run-chart-bundle'] });
    queryClient.removeQueries({ queryKey: ['result-ledger'] });
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['policies-overview'] }),
      queryClient.invalidateQueries({ queryKey: ['history-runs'] }),
      queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
    ]);
    return {
      toastMessage: `미참조 정리 완료: 전략 ${res.deleted_policies}건 · 백테스트 ${res.deleted_runs}건 삭제`,
    };
  }
  if (pending.kind === 'policy') {
    await client.deleteResource('policy', pending.policy.policy_id);
    if (selectedPolicyId === pending.policy.policy_id) {
      params.onClearPolicySelection();
    }
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ['policies-overview'] }),
      queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
    ]);
    return { toastMessage: `전략 삭제 완료: ${pending.policy.name}` };
  }
  if (!activeRunId) return { toastMessage: null };
  await client.deleteResource('run', activeRunId);
  params.onClearRunSelection();
  queryClient.removeQueries({ queryKey: ['run-chart-bundle', client.getBaseUrl(), activeRunId] });
  queryClient.removeQueries({ queryKey: ['result-ledger', client.getBaseUrl(), activeRunId] });
  await Promise.all([
    queryClient.invalidateQueries({ queryKey: ['history-runs'] }),
    queryClient.invalidateQueries({ queryKey: ['policies-overview'] }),
    queryClient.invalidateQueries({ queryKey: ['storage-usage'] }),
  ]);
  return { toastMessage: '선택한 백테스트 기록을 삭제했습니다.' };
}

export function strategyConfirmErrorFallback(kind: StrategyConfirmAction['kind']): string {
  if (kind === 'prune') return '미참조 전략·백테스트 정리 실패';
  if (kind === 'policy') return '전략 삭제 실패';
  return '백테스트 삭제 실패';
}

export async function fetchPoliciesOverviewWithFallback(
  client: McpDesktopClient,
  signal?: AbortSignal,
): Promise<PolicyOverviewPage> {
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
}

export async function fetchRunChartBundleWithFallback(
  client: McpDesktopClient,
  params: {
    run_id: string;
    model_id: string | null;
    preferred_policy_id: string | null;
  },
  signal?: AbortSignal,
): Promise<RunChartBundle> {
  try {
    const bundle = await client.fetchRunChartBundle({ ...params, max_points: 600 }, signal);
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
      const summary = await client.resultQuerySummary(params.run_id, signal);
      return { summary, model_costs: null, equity_chart: null };
    }
    throw err;
  }
}
