import { useQuery } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type { PortfolioOverviewMetric } from '@/lib/contracts';
import { formatPercentFromRatio } from '@/lib/decimal';
import { ratioText, SMALL_SAMPLE } from '../home/overviewFormat';
import { explainReason } from '../home/overviewNotes';

function Stat({ label, metric, render }: { label: string; metric: PortfolioOverviewMetric; render: (v: string) => string | null }) {
  const text = metric.value === null ? null : render(metric.value);
  const why = text === null ? explainReason(metric.unavailable_reason)?.text : null;
  return (
    <div>
      <dt className="text-caption text-[var(--muted-foreground)]">{label}</dt>
      <dd className="num font-semibold">
        {text ?? <span className="text-[var(--unknown)] font-medium">산출 불가</span>}
        {why ? <span className="block text-caption font-normal text-[var(--meta)]">{why}</span> : null}
      </dd>
    </div>
  );
}

/**
 * Closed paper trades, win rate and profit factor across every paper session, from the same
 * portfolio overview the 지금 screen reads. Unknown stays "산출 불가", never 0.
 */
export function PaperTradeStats({ client }: { client: McpDesktopClient }) {
  const query = useQuery({
    queryKey: ['portfolio-overview', client.getBaseUrl()],
    queryFn: ({ signal }) => client.portfolioOverview(signal),
    retry: false,
  });
  const trades = query.data?.paper.trades;
  if (!trades) {
    return (
      <p role="status" className="text-caption text-[var(--muted-foreground)]">
        {query.isError ? '거래 통계를 불러오지 못했습니다.' : '거래 통계 조회 중…'}
      </p>
    );
  }
  const unavailable = explainReason(trades.unavailable_reason);
  return (
    <section aria-label="모의투자 거래 통계" className="rounded-md border border-[var(--border)] bg-[var(--card)] px-3.5 py-3 space-y-2">
      <div className="flex flex-wrap items-baseline gap-x-3">
        <h2 className="text-section font-semibold">거래 통계</h2>
        <span className="text-caption text-[var(--muted-foreground)]">
          모의투자 전체 세션 · 수수료 반영{query.isError ? ' · 새로 불러오지 못해 마지막 값입니다' : ''}
          {trades.closed > 0 && trades.closed < SMALL_SAMPLE ? ' · 표본이 적어 참고용' : ''}
        </span>
      </div>
      {unavailable ? (
        <p className="text-caption text-[var(--unknown)]">거래 통계를 계산하지 못했습니다. {unavailable.text}</p>
      ) : (
        <dl className="grid grid-cols-3 gap-3 text-body">
          <div>
            <dt className="text-caption text-[var(--muted-foreground)]">청산 거래</dt>
            <dd className="num font-semibold">{trades.closed.toLocaleString('ko-KR')}건</dd>
          </div>
          <Stat label="승률" metric={trades.win_rate_ratio} render={(v) => formatPercentFromRatio(v)} />
          <Stat label="손익비" metric={trades.profit_factor} render={ratioText} />
        </dl>
      )}
    </section>
  );
}
