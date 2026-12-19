import type React from 'react';
import type {
  AlexandriaDebriefReceipt,
  AutomationAccountDayBaselineStatus,
  AutomationDailyDebrief,
  AutomationOperationalDashboard,
  AutomationSessionMode,
  DecimalString,
} from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import {
  labelOfAlexandriaFlag,
  labelOfBaselineSource,
  labelOfBaselineVerificationState,
  labelOfBlockReason,
  labelOfDebriefCompleteness,
  labelOfDebriefUnavailable,
  labelOfRegimeStatus,
  labelOfReviewMetricUnavailable,
} from '@/lib/liveops/labels';
import { releasesOf } from '@/lib/liveops/operatorCommands';
import { MoneyValue } from '@/components/ui/Primitives';
import { QueryState } from '@/components/ui/QueryState';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { EpisodeResults, type EpisodeResultsState } from './EpisodeResults';

const REGIME_LABELS: Record<string, string> = {
  TREND_UP: '상승 추세',
  TREND_DOWN: '하락 추세',
  CHOP: '횡보',
  UNKNOWN: '판별 불가',
};

const RECEIPT_FLAGS = [
  'source_readable',
  'canonical_identity_resolved',
  'duplicate_safe',
  'indexed',
  'vector_indexed',
  'graph_linked',
  'temporal_linked',
] as const;

function Money({ label, value, pnl = false }: { label: string; value: DecimalString | null | undefined; pnl?: boolean }) {
  return (
    <div className="flex items-baseline justify-between gap-2">
      <dt className="min-w-0 text-[var(--muted-foreground)]">{label}</dt>
      <dd className="shrink-0 text-right whitespace-nowrap">
        <MoneyValue value={value} decimals={pnl ? 2 : 0} signed={pnl} colored={pnl} />
      </dd>
    </div>
  );
}

/**
 * Total PnL of the session as the review reports it. A released position has no sale price, so the
 * server gives no total and says why; it is shown as unavailable with that reason, never as 0, and
 * each release is listed (the app sold nothing).
 */
function TotalPnlAndReleases({ review }: { review: AutomationOperationalDashboard['review'] | undefined }) {
  const metric = review?.cumulative_net_pnl_krw;
  const releases = releasesOf(review);
  if (!metric || (metric.value !== null && releases.length === 0)) return null;
  const reason = metric.value === null ? labelOfReviewMetricUnavailable(metric.unavailable_reason ?? '') : null;
  return (
    <div data-testid="session-total-pnl" className="mt-1 space-y-0.5">
      <div className="flex items-baseline justify-between gap-2">
        <span className="text-[var(--muted-foreground)]">총 손익 (복기 기준)</span>
        <span className="text-right whitespace-nowrap">
          {metric.value === null ? (
            <span data-testid="total-pnl-unavailable" className="font-semibold">
              산출 불가
            </span>
          ) : (
            <MoneyValue value={metric.value} decimals={2} signed colored />
          )}
        </span>
      </div>
      {reason ? (
        <p className="text-caption">
          <StatusGlyph kind="warn" label={reason.label} />
          {metric.unavailable_reason ? (
            <code className="num ml-2 text-[var(--meta)] select-all">{metric.unavailable_reason}</code>
          ) : null}
        </p>
      ) : null}
      {releases.length > 0 ? (
        <ul data-testid="position-releases" className="text-caption space-y-0.5">
          {releases.map((release) => (
            <li key={release.request_id} className="flex flex-wrap gap-x-2">
              <span className="num font-semibold">{release.quantity}</span>
              <span>보유 기록 해제 · 앱이 판매하지 않음</span>
              <span className="num text-[var(--meta)]">{formatClock(release.released_at_utc)} (KST)</span>
              <span className="break-words">사유: {release.reason}</span>
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

function Column({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="min-w-0 px-3 py-2 break-words border-b border-r border-[var(--border)]">
      <h3 className="text-section font-semibold mb-1">{title}</h3>
      {children}
    </section>
  );
}

function MockBaselineMissing() {
  const lines: Array<[string, string]> = [
    ['무슨 일', '보유 자산의 UTC 00:00 기준 캔들이 없어 오늘 모의 손실 기준이 만들어지지 않았습니다'],
    ['현재 조치', '신규 진입 보류 · 보유 자산과 기존 주문·체결은 그대로'],
    ['할 일', '이 화면에서는 기록할 수 없습니다. 데이터 수집 후 다음 UTC 일자 전환을 기다리거나 데스크톱 MCP 기준선 도구로 기록하십시오'],
  ];
  return (
    <div className="space-y-1">
      <StatusGlyph kind="warn" label="모의 손실 기준 없음" />
      <dl className="space-y-0.5 leading-relaxed">
        {lines.map(([term, text]) => (
          <div key={term} className="flex gap-2">
            <dt className="w-16 shrink-0 text-[var(--muted-foreground)]">{term}</dt>
            <dd className="min-w-0">{text}</dd>
          </div>
        ))}
      </dl>
    </div>
  );
}

/** Read-only: the desktop UI never records a baseline. */
function BaselineCard({
  mode,
  status,
  loading,
  failed,
  error,
  updatedAtMs,
  onRetry,
}: {
  mode: AutomationSessionMode;
  status: AutomationAccountDayBaselineStatus | null;
  loading: boolean;
  failed: boolean;
  error?: unknown;
  updatedAtMs?: number | null;
  onRetry?: () => void;
}) {
  if (!status) {
    if (failed || loading) {
      return (
        <QueryState
          status={failed ? 'error' : 'loading'}
          subject="일일 손실 기준"
          error={error}
          onRetry={onRetry}
          skeletonRows={2}
        />
      );
    }
    return <p className="text-[var(--muted-foreground)]">기준선 정보가 없습니다.</p>;
  }
  if (failed) {
    return (
      <QueryState status="error" hasData subject="일일 손실 기준" error={error} lastKnownAtMs={updatedAtMs} onRetry={onRetry}>
        <BaselineBody mode={mode} status={status} />
      </QueryState>
    );
  }
  return <BaselineBody mode={mode} status={status} />;
}

function BaselineBody({ mode, status }: { mode: AutomationSessionMode; status: AutomationAccountDayBaselineStatus }) {
  const baseline = status.baseline;
  const legacy = status.legacy_mock_baseline ?? null;
  if (mode === 'MOCK' && !legacy && !baseline?.sufficient_for_risk_admission) {
    return <MockBaselineMissing />;
  }
  const reasons = Array.from(new Set(status.block_reasons.map((reason) => labelOfBlockReason(reason))));
  return (
    <>
      <dl className="space-y-0.5">
        <Money label="개시 평가자산" value={baseline ? baseline.total_equity_krw : legacy?.baseline_equity_krw} />
        <div className="flex justify-between gap-2">
          <dt className="text-[var(--muted-foreground)]">기준 일자 (UTC)</dt>
          <dd className="num">{status.day_utc}</dd>
        </div>
        {baseline ? (
          <>
            <div className="flex justify-between gap-2">
              <dt className="text-[var(--muted-foreground)]">출처</dt>
              <dd>{labelOfBaselineSource(baseline.source)}</dd>
            </div>
            <div className="flex justify-between gap-2">
              <dt className="text-[var(--muted-foreground)]">검증</dt>
              <dd>{labelOfBaselineVerificationState(baseline.verification_state)}</dd>
            </div>
          </>
        ) : null}
      </dl>
      {status.admission_blocked ? (
        <div data-testid="baseline-block-reasons" className="mt-1">
          <StatusGlyph kind="warn" label="신규 진입 보류" />
          {reasons.length > 0 ? (
            <ul className="mt-0.5 space-y-0.5 pl-4 list-disc break-words [overflow-wrap:anywhere]">
              {reasons.map((reason) => (
                <li key={reason}>{reason}</li>
              ))}
            </ul>
          ) : null}
        </div>
      ) : null}
    </>
  );
}

export function DailyReviewTab({
  mode,
  kstDate,
  onKstDateChange,
  baseline,
  baselineLoading = false,
  baselineFailed = false,
  baselineError,
  baselineUpdatedAtMs = null,
  onRetryBaseline,
  debrief,
  receipt,
  regime,
  review,
  episodes,
}: {
  mode: AutomationSessionMode;
  kstDate: string;
  onKstDateChange: (date: string) => void;
  baseline: AutomationAccountDayBaselineStatus | null;
  baselineLoading?: boolean;
  baselineFailed?: boolean;
  baselineError?: unknown;
  baselineUpdatedAtMs?: number | null;
  onRetryBaseline?: () => void;
  debrief: AutomationDailyDebrief | null;
  receipt: AlexandriaDebriefReceipt | null;
  regime?: AutomationOperationalDashboard['market_regime'];
  review?: AutomationOperationalDashboard['review'];
  /** Closed-trade results of this session; omitted where the caller reads none. */
  episodes?: EpisodeResultsState;
}) {
  const regimeLabel = regime?.observation?.label ?? regime?.observation?.regime;
  return (
    <div className="text-body">
      <div className="h-9 px-3 flex items-center gap-3 border-b border-[var(--border)]">
        <label className="flex items-center gap-2">
          <span className="text-[var(--muted-foreground)]">복기 일자 (KST)</span>
          <input
            type="date"
            value={kstDate}
            onChange={(event) => onKstDateChange(event.target.value)}
            className="control-field h-6 px-1 num"
          />
        </label>
        <span>{labelOfDebriefCompleteness(debrief?.completeness)}</span>
        <span className="ml-auto truncate text-[var(--muted-foreground)]">
          시장 국면: {regimeLabel ? (REGIME_LABELS[regimeLabel] ?? '미분류') : '—'} · {labelOfRegimeStatus(regime?.status)}
          {regime?.source_cutoff_utc ? ` · 기준 ${formatClock(regime.source_cutoff_utc)}` : ''}
        </span>
      </div>

      <div className="grid grid-cols-[repeat(auto-fit,minmax(15rem,1fr))]">
        <Column title="일일 손실 기준 (UTC 00:00)">
          <BaselineCard
            mode={mode}
            status={baseline}
            loading={baselineLoading}
            failed={baselineFailed}
            error={baselineError}
            updatedAtMs={baselineUpdatedAtMs}
            onRetry={onRetryBaseline}
          />
        </Column>

        <Column title="세션 손익">
          <dl className="space-y-0.5">
            <Money label="일중 순손익" value={debrief?.intraday_net_pnl_krw} pnl />
            <Money label="일중 실현 손익" value={debrief?.intraday_realized_pnl_krw} pnl />
            <Money label="일중 수수료" value={debrief?.intraday_fees_krw} />
            <Money label="세션 누적 순손익" value={debrief?.cumulative_session_net_pnl_krw} pnl />
            <div className="flex justify-between gap-2">
              <dt className="text-[var(--muted-foreground)]">체결 / 지연 수신</dt>
              <dd className="num">
                {debrief ? `${debrief.executed_fill_count} / ${debrief.late_received_fill_count}` : '—'}
              </dd>
            </div>
          </dl>
          <TotalPnlAndReleases review={review} />
        </Column>

        <Column title="계좌 전체 자산 (별도 출처)">
          <dl className="space-y-0.5">
            <Money label="KST 개시 자산" value={debrief?.opening_equity_krw} />
            <Money label="최근 관측 자산" value={debrief?.observed_equity_krw} />
            <Money label="계좌 순변동" value={debrief?.account_equity_change_krw} pnl />
          </dl>
        </Column>
      </div>

      {episodes ? <EpisodeResults state={episodes} /> : null}

      <div className="px-3 py-2 border-t border-[var(--border)] space-y-1">
        {debrief?.unavailable_reasons.length ? (
          <section aria-label="산출하지 못한 항목" data-testid="debrief-unavailable">
            <p className="font-semibold">
              <StatusGlyph kind="warn" label={`산출하지 못한 항목 ${debrief.unavailable_reasons.length}건 · 해당 칸은 —로 표시합니다`} />
            </p>
            <ul className="mt-0.5 space-y-0.5">
              {debrief.unavailable_reasons.map((code) => {
                const { label, known } = labelOfDebriefUnavailable(code);
                return (
                  <li key={code} className="flex flex-wrap items-baseline gap-x-2">
                    <span>{label}</span>
                    {known ? (
                      <code className="num text-caption text-[var(--meta)] select-all" title="원본 사유 코드">
                        {code}
                      </code>
                    ) : (
                      <span className="text-caption text-[var(--warn)]">이 앱이 알지 못하는 코드</span>
                    )}
                  </li>
                );
              })}
            </ul>
          </section>
        ) : null}
        {receipt ? (
          <ul aria-label="복기 영수증 검증" className="flex flex-wrap gap-x-3 gap-y-0.5 text-caption">
            {RECEIPT_FLAGS.map((flag) => {
              // A null flag means the provider supplied no evidence; it is never "아니오".
              const value = receipt[flag];
              return (
                <li key={flag}>
                  {labelOfAlexandriaFlag(flag)}: {value === null ? '미제공' : value ? '예' : '아니오'}
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="text-caption text-[var(--meta)]">해당 일자의 복기 영수증이 아직 없습니다.</p>
        )}
      </div>
    </div>
  );
}
