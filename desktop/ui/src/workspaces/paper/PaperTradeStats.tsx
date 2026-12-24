import { useQuery } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type { PortfolioOverviewMetric } from '@/lib/contracts';
import { RelativeTime } from '@/components/ui/RelativeTime';
import { formatPercentFromRatio } from '@/lib/decimal';
import { ratioText, SMALL_SAMPLE } from '../home/overviewFormat';
import { explainReason } from '../home/overviewNotes';

/** One figure of the line; unknown reads "산출 불가" (with the server's reason on hover), never 0. */
function figure(label: string, metric: PortfolioOverviewMetric, render: (v: string) => string | null) {
  const text = metric.value === null ? null : render(metric.value);
  return text !== null ? `${label} ${text}` : null;
}

/**
 * One line in the 모의투자 header: closed paper trades, win rate and profit factor across every paper
 * session, from the same portfolio overview the 지금 screen reads. It says "전체 모의 세션" because it is
 * not the selected session's figure.
 */
export function PaperTradeStats({ client }: { client: McpDesktopClient }) {
  const query = useQuery({
    queryKey: ['portfolio-overview', client.getBaseUrl()],
    queryFn: ({ signal }) => client.portfolioOverview(signal),
    retry: false,
  });
  const trades = query.data?.paper.trades;
  const line = 'text-caption text-[var(--muted-foreground)]';
  if (!trades) {
    return (
      <p role="status" aria-label="전체 모의 세션 거래 통계" className={line}>
        전체 모의 세션 · {query.isError ? '거래 통계를 불러오지 못했습니다' : '거래 통계 조회 중…'}
      </p>
    );
  }
  const unavailable = explainReason(trades.unavailable_reason);
  if (unavailable) {
    return (
      <p aria-label="전체 모의 세션 거래 통계" title={unavailable.text} className="text-caption text-[var(--unknown)]">
        전체 모의 세션 · 거래 통계를 계산하지 못했습니다
      </p>
    );
  }
  const win = figure('승률', trades.win_rate_ratio, (v) => formatPercentFromRatio(v));
  const factor = figure('손익비', trades.profit_factor, ratioText);
  const missing = (label: string, metric: PortfolioOverviewMetric) => (
    <span title={explainReason(metric.unavailable_reason)?.text} className="text-[var(--unknown)]">
      {label} 산출 불가
    </span>
  );
  return (
    <p aria-label="전체 모의 세션 거래 통계" className={`${line} num`}>
      전체 모의 세션 · 청산 {trades.closed.toLocaleString('ko-KR')}건 ·{' '}
      {win ?? missing('승률', trades.win_rate_ratio)} · {factor ?? missing('손익비', trades.profit_factor)}
      {trades.closed > 0 && trades.closed < SMALL_SAMPLE ? ' · 표본이 적어 참고용' : ''}
      {query.isError ? <> · 갱신 <RelativeTime atMs={query.dataUpdatedAt || null} /> · 새로 불러오지 못했습니다</> : null}
    </p>
  );
}
