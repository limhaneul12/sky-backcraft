import { useQuery } from '@tanstack/react-query';
import type { McpDesktopClient } from '@/lib/api';
import type { AutomationSessionView, LiveOpsBundleResponse } from '@/lib/contracts';
import { selectMatchingDebriefReceipt } from '@/lib/liveops/debriefReceipt';
import { DailyReviewTab } from '../liveops/DailyReviewTab';

/** Mounted only while its disclosure is open, so its two reads run only when someone looks. */
export function ReviewSection({
  client,
  bundle,
  session,
  kstDate,
  onKstDateChange,
}: {
  client: McpDesktopClient;
  bundle: LiveOpsBundleResponse;
  session: AutomationSessionView;
  kstDate: string;
  onKstDateChange: (next: string | null) => void;
}) {
  const baselineQuery = useQuery({
    queryKey: ['automation-baseline', client.getBaseUrl(), session.session_id, bundle.server_utc_date],
    queryFn: ({ signal }) => client.automationSessionBaseline(session.session_id, bundle.server_utc_date, signal),
    enabled: bundle.baseline === null,
    retry: false,
  });
  const performanceQuery = useQuery({
    queryKey: ['automation-performance', client.getBaseUrl(), session.session_id],
    queryFn: ({ signal }) => client.automationSessionPerformance(session.session_id, signal),
    retry: false,
  });
  const dashboard = bundle.dashboard ?? null;
  const debrief = dashboard?.daily_debrief ?? null;
  return (
    <DailyReviewTab
      mode={session.mode}
      kstDate={kstDate}
      onKstDateChange={(next) => onKstDateChange(next || null)}
      baseline={bundle.baseline ?? baselineQuery.data ?? null}
      baselineLoading={baselineQuery.isLoading}
      baselineFailed={baselineQuery.isError}
      baselineError={baselineQuery.error}
      baselineUpdatedAtMs={baselineQuery.dataUpdatedAt || null}
      onRetryBaseline={() => void baselineQuery.refetch()}
      debrief={debrief}
      receipt={selectMatchingDebriefReceipt(debrief, dashboard?.latest_alexandria_receipt)}
      regime={dashboard?.market_regime}
      review={dashboard?.review}
      episodes={{
        summary: performanceQuery.data ? (performanceQuery.data.episode_summary ?? null) : undefined,
        loading: performanceQuery.isLoading,
        failed: performanceQuery.isError,
        error: performanceQuery.error,
        updatedAtMs: performanceQuery.dataUpdatedAt || null,
        onRetry: () => void performanceQuery.refetch(),
      }}
    />
  );
}
