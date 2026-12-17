import { QueryState } from '@/components/ui/QueryState';
import type { AutomationStrategyEpisodeSummary } from '@/lib/contracts';
import { episodeSummaryToTradeStats } from '../home/overviewFormat';
import { explainReason } from '../home/overviewNotes';
import { ProfitFactorRow, WinPair } from '../home/ModeBook';

const n = (value: number) => value.toLocaleString('ko-KR');

/** One session's read of its episode summary; the review tab fills it from a lazy, abortable query. */
export interface EpisodeResultsState {
  /** `undefined` while nothing was read; `null` when the server answered without a summary. */
  summary: AutomationStrategyEpisodeSummary | null | undefined;
  loading: boolean;
  failed: boolean;
  error?: unknown;
  updatedAtMs?: number | null;
  onRetry?: () => void;
}

function Body({ summary }: { summary: AutomationStrategyEpisodeSummary }) {
  const trades = episodeSummaryToTradeStats(summary);
  const unavailable = explainReason(trades.unavailable_reason);
  const basis = `청산 ${n(trades.closed)}건 기준`;
  if (unavailable) {
    return (
      <p data-testid="episodes-unavailable" className="text-caption text-[var(--unknown)]">
        산출 불가 · {unavailable.text}
      </p>
    );
  }
  if (trades.closed === 0) {
    return (
      <p data-testid="episodes-empty" className="text-caption text-[var(--muted-foreground)]">
        아직 청산된 거래가 없습니다
      </p>
    );
  }
  return (
    <div className="space-y-3">
      <WinPair trades={trades} />
      <ProfitFactorRow trades={trades} basis={basis} />
      <p className="text-caption text-[var(--meta)]">
        열린 거래 <span className="num">{n(summary.open_episode_count)}</span>건과 앱이 팔지 않고 해제한 거래{' '}
        <span className="num">{n(summary.excluded_external_release_count)}</span>건은 통계에서 뺐습니다
      </p>
    </div>
  );
}

/** Per-session closed-trade results: wins by count against wins by money, and the profit factor. */
export function EpisodeResults({ state }: { state: EpisodeResultsState }) {
  const { summary, loading, failed, error, updatedAtMs, onRetry } = state;
  const hasSummary = summary !== undefined && summary !== null;
  return (
    <section aria-label="세션 거래 결과" data-testid="episode-results" className="px-3 py-2 border-t border-[var(--border)] space-y-1">
      <h3 className="text-section font-semibold">세션 거래 결과 <span className="text-caption font-normal text-[var(--muted-foreground)]">청산된 거래 · 수수료 반영</span></h3>
      {hasSummary ? (
        failed ? (
          <QueryState status="error" hasData subject="세션 거래 결과" error={error} lastKnownAtMs={updatedAtMs} onRetry={onRetry}>
            <Body summary={summary} />
          </QueryState>
        ) : (
          <Body summary={summary} />
        )
      ) : failed || loading ? (
        <QueryState status={failed ? 'error' : 'loading'} subject="세션 거래 결과" error={error} onRetry={onRetry} skeletonRows={2} />
      ) : (
        <p data-testid="episodes-not-sent" className="text-caption text-[var(--unknown)]">
          산출 불가 · 서버가 이 세션의 거래 결과 요약을 보내지 않았습니다
        </p>
      )}
    </section>
  );
}
