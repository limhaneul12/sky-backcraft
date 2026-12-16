import { memo, useMemo, useState, type ReactNode } from 'react';
import type {
  CandleRecord,
  ChartMarkerDto,
  ChartOverlayPoint,
  EquityChartPoint,
  ModelResultSummary,
  RunChartBundle,
  RunHistoryEntry,
} from '@/lib/contracts';
import { decimalSign, formatKrw, formatPercentFromRatio } from '@/lib/decimal';
import { MoneyValue } from '@/components/ui/Primitives';
import { ResearchMultiPaneChart } from '@/components/ResearchMultiPaneChart';
import { DirectionValue } from '@/components/ui/DirectionValue';
import { EvidenceLine } from '@/components/ui/EvidenceLine';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { resolveModelStrategyName } from './strategyWorkspaceModel';

interface BacktestSummaryAndChartProps {
  bundle: RunChartBundle | null;
  bundleLoading: boolean;
  bundleError: boolean;
  bundleReceivedAt: string | null;
  activeModel: ModelResultSummary | null;
  activeRunEntry: RunHistoryEntry | null;
  policyNameById: Map<string, string>;
  balanceMasked: boolean;
  theme: 'dark' | 'light';
  onInspectRunEvidence: () => void;
  children?: ReactNode;
}

export const BacktestSummaryAndChart = memo(function BacktestSummaryAndChart({
  bundle,
  bundleLoading,
  bundleError,
  bundleReceivedAt,
  activeModel,
  activeRunEntry,
  policyNameById,
  balanceMasked,
  theme,
  onInspectRunEvidence,
  children,
}: BacktestSummaryAndChartProps) {
  const [showEma, setShowEma] = useState(true);
  const [showMarkers, setShowMarkers] = useState(true);

  const summary = bundle?.summary ?? null;

  const equityPoints: EquityChartPoint[] = useMemo(() => {
    const chart = bundle?.equity_chart;
    if (!chart) return [];
    return chart.records ?? chart.points ?? chart.marks ?? [];
  }, [bundle]);

  const chartCandles: CandleRecord[] = useMemo(
    () => bundle?.equity_chart?.candles ?? [],
    [bundle],
  );

  const chartEma20: ChartOverlayPoint[] = useMemo(() => bundle?.ema_20 ?? [], [bundle]);
  const chartEma60: ChartOverlayPoint[] = useMemo(() => bundle?.ema_60 ?? [], [bundle]);
  const chartMarkers: ChartMarkerDto[] = useMemo(() => bundle?.markers ?? [], [bundle]);

  const netPnlDecimal = bundle?.net_pnl ?? bundle?.equity_chart?.net_pnl ?? null;
  const maxDrawdownRatio =
    bundle?.max_drawdown_ratio ?? bundle?.equity_chart?.max_drawdown_ratio ?? null;
  const drawdownKnown = decimalSign(maxDrawdownRatio) !== 'unknown';

  return (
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
              value={bundle?.model_costs?.total_fees ?? activeModel?.total_fees}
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
          stale={bundleError}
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
                value: bundle?.model_costs?.price_cost_attribution_unit ?? null,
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
            {bundleLoading ? (
              <StatusGlyph
                kind="progress"
                label="차트 조회 중"
                className="text-caption text-[var(--muted-foreground)]"
              />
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
              onClick={onInspectRunEvidence}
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
        {children}
      </div>
    </div>
  );
});
