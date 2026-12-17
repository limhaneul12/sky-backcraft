import { useQuery } from '@tanstack/react-query';
import { LayoutDashboard } from 'lucide-react';
import { OfflineGuardBanner } from '@/components/ui/Primitives';
import { QueryState, deriveQueryStatus } from '@/components/ui/QueryState';
import { formatClock, formatUtcDetail } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { ModeBook } from './ModeBook';
import { OverviewNotice } from './OverviewNotice';

const REFRESH_MS = 30_000;

function ReadingGuide() {
  return (
    <details className="rounded-md border border-[var(--border)] bg-[var(--card)] p-3 text-body">
      <summary className="cursor-pointer font-medium text-[var(--foreground)]">숫자 읽는 법</summary>
      <div className="mt-2 space-y-2 text-[var(--muted-foreground)]">
        <p>이긴 횟수가 적어도 번 금액이 잃은 금액보다 크면 이익입니다. 횟수 막대와 금액 막대를 함께 봅니다.</p>
        <p>
          예: 1승 +500만원, 100패 −300만원이면 승률은 약 0.99%지만 손익비(총이익 ÷ 총손실)는 500 ÷ 300 = 1.67입니다.
          평균 손익비는 평균 이익 500만원 ÷ 평균 손실 3만원 = 166.67이고, 순실현은 +200만원입니다.
        </p>
        <p>모든 손익은 수수료를 뺀 순손익입니다. 실투자와 모의투자는 별도 장부라 합산하지 않습니다.</p>
      </div>
    </details>
  );
}

export function HomeWorkspace() {
  const { client, authExpired } = useWorkbench();
  const query = useQuery({
    queryKey: ['portfolio-overview', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.portfolioOverview(signal);
    },
    enabled: Boolean(client) && !authExpired,
    // The workspace mounts only while open; react-query also pauses the interval while the window is hidden.
    refetchInterval: REFRESH_MS,
    retry: false,
  });
  const data = query.data;

  if (!client) return <OfflineGuardBanner workspaceTitle="홈" />;

  const status = deriveQueryStatus({
    isPending: query.isPending,
    isError: query.isError,
    hasData: data !== undefined,
    isEmpty: data !== undefined && data.live.sessions_total + data.paper.sessions_total === 0,
  });

  return (
    <section aria-label="홈 · 실투자와 모의투자 요약" className="flex-1 min-h-0 flex flex-col overflow-hidden bg-[var(--card)] text-body">
      <div className="shrink-0 px-4 py-2 bg-[var(--content)] border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-2">
        <div className="flex items-center gap-2">
          <LayoutDashboard className="w-3.5 h-3.5 text-[var(--primary)]" strokeWidth={1.6} />
          <h1 className="text-section font-semibold text-[var(--foreground)]">홈</h1>
          <span className="text-caption text-[var(--muted-foreground)]">읽기 전용 · 수수료를 뺀 순손익 · 실투자와 모의투자는 합산하지 않음</span>
        </div>
        {data ? (
          <span className="text-caption text-[var(--muted-foreground)] num" title={formatUtcDetail(data.as_of_utc)}>
            기준 시각 {formatClock(data.as_of_utc, { year: true, zone: true })}
          </span>
        ) : null}
      </div>

      <div className="flex-1 min-h-0 overflow-y-auto scroll-thin p-4 space-y-3">
        <QueryState
          status={status}
          subject="요약"
          hasData={data !== undefined}
          error={query.error}
          lastKnownAtMs={query.dataUpdatedAt || null}
          onRetry={() => void query.refetch()}
          empty={{ title: '집계할 세션이 없습니다', description: '실투자나 모의투자 세션이 만들어지면 여기에 요약됩니다.' }}
        >
          {data ? (
            <>
              <OverviewNotice data={data} />
              <div className="grid grid-cols-1 xl:grid-cols-[minmax(0,5fr)_minmax(0,4fr)] gap-3 items-start">
                <ModeBook title="실투자" mode={data.live} primary />
                <ModeBook title="모의투자" mode={data.paper} />
              </div>
              <ReadingGuide />
            </>
          ) : null}
        </QueryState>
      </div>
    </section>
  );
}
