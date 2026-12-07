import type React from 'react';
import type {
  AlexandriaDebriefReceipt,
  AutomationAccountDayBaselineStatus,
  AutomationDailyDebrief,
  AutomationOperationalDashboard,
  AutomationSessionMode,
  DecimalString,
} from '@/lib/contracts';
import { formatUtcShort } from '@/lib/decimal';
import {
  labelOfAlexandriaFlag,
  labelOfBaselineSource,
  labelOfBaselineVerificationState,
  labelOfBlockReason,
  labelOfDebriefCompleteness,
  labelOfRegimeStatus,
} from '@/lib/liveops/labels';
import { MoneyValue } from '@/components/ui/Primitives';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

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
      <dt className="text-[var(--muted-foreground)]">{label}</dt>
      <dd className="text-right whitespace-nowrap">
        <MoneyValue value={value} decimals={pnl ? 2 : 0} signed={pnl} colored={pnl} />
      </dd>
    </div>
  );
}

function Column({ title, children }: { title: string; children: React.ReactNode }) {
  return (
    <section className="min-w-0 px-3 py-2">
      <h3 className="text-[13px] font-semibold mb-1">{title}</h3>
      {children}
    </section>
  );
}

function MockBaselineMissing() {
  const lines: Array<[string, string]> = [
    ['무슨 일', '보유 자산의 UTC 00:00 기준 캔들이 없어 오늘 모의 손실 기준이 만들어지지 않았습니다'],
    ['현재 조치', '신규 진입 보류 · 보유 자산과 기존 주문·체결은 그대로'],
    ['할 일', '이 화면에서는 기록할 수 없습니다. 데이터 수집 후 다음 UTC 일자 전환을 기다리거나 데스크톱 MCP 기준선 도구로 기록하세요'],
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
}: {
  mode: AutomationSessionMode;
  status: AutomationAccountDayBaselineStatus | null;
  loading: boolean;
  failed: boolean;
}) {
  if (!status) {
    return (
      <p className="text-[var(--muted-foreground)]">
        {failed ? '기준선을 불러오지 못했습니다. 서버의 위험 판정은 그대로 적용됩니다. 탭을 다시 열어 조회하세요.' : loading ? '기준선 조회 중' : '기준선 정보가 없습니다.'}
      </p>
    );
  }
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
        <p className="mt-1">
          <StatusGlyph kind="warn" label={`신규 진입 보류${reasons.length ? ` — ${reasons.join(', ')}` : ''}`} />
        </p>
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
  debrief,
  receipt,
  regime,
}: {
  mode: AutomationSessionMode;
  kstDate: string;
  onKstDateChange: (date: string) => void;
  baseline: AutomationAccountDayBaselineStatus | null;
  baselineLoading?: boolean;
  baselineFailed?: boolean;
  debrief: AutomationDailyDebrief | null;
  receipt: AlexandriaDebriefReceipt | null;
  regime?: AutomationOperationalDashboard['market_regime'];
}) {
  const regimeLabel = regime?.observation?.label ?? regime?.observation?.regime;
  return (
    <div className="text-[13px]">
      <div className="h-8 px-3 flex items-center gap-3 border-b border-[var(--border)]">
        <label className="flex items-center gap-2">
          <span className="text-[var(--muted-foreground)]">복기 일자 (KST)</span>
          <input
            type="date"
            value={kstDate}
            onChange={(event) => onKstDateChange(event.target.value)}
            className="h-6 px-1 rounded border border-[var(--border)] bg-[var(--background)] num"
          />
        </label>
        <span>{labelOfDebriefCompleteness(debrief?.completeness)}</span>
        <span className="ml-auto truncate text-[var(--muted-foreground)]">
          시장 국면: {regimeLabel ? (REGIME_LABELS[regimeLabel] ?? '미분류') : '—'} · {labelOfRegimeStatus(regime?.status)}
          {regime?.source_cutoff_utc ? ` · 기준 ${formatUtcShort(regime.source_cutoff_utc)}` : ''}
        </span>
      </div>

      <div className="grid grid-cols-3 divide-x divide-[var(--border)]">
        <Column title="일일 손실 기준 (UTC 00:00)">
          <BaselineCard mode={mode} status={baseline} loading={baselineLoading} failed={baselineFailed} />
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
        </Column>

        <Column title="계좌 전체 자산 (별도 출처)">
          <dl className="space-y-0.5">
            <Money label="KST 개시 자산" value={debrief?.opening_equity_krw} />
            <Money label="최근 관측 자산" value={debrief?.observed_equity_krw} />
            <Money label="계좌 순변동" value={debrief?.account_equity_change_krw} pnl />
          </dl>
        </Column>
      </div>

      <div className="px-3 py-2 border-t border-[var(--border)] space-y-1">
        {debrief?.unavailable_reasons.length ? (
          <p className="text-[var(--warning)]">
            산출하지 못한 항목 {debrief.unavailable_reasons.length}건 · 원문은 근거 패널에서 확인하세요
          </p>
        ) : null}
        {receipt ? (
          <ul aria-label="복기 영수증 검증" className="flex flex-wrap gap-x-3 gap-y-0.5 text-[11px]">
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
          <p className="text-[11px] text-[var(--muted-foreground)]">해당 일자의 복기 영수증이 아직 없습니다.</p>
        )}
      </div>
    </div>
  );
}
