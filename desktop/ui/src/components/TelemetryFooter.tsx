import { useQuery } from '@tanstack/react-query';
import { realtimeChip, accountFeedView } from '@/lib/connection';
import { formatBytes, ratioPercent } from '@/lib/decimal';
import { useWorkbench } from '@/state/workbench';
import { RelativeTime } from './ui/RelativeTime';
import { StatusGlyph } from './ui/StatusGlyph';
import { useControlSnapshot } from './GlobalAuthorityBanner';

export function TelemetryFooter() {
  const {
    client,
    bootstrap,
    setWorkspace,
    realtimeStatus,
    streamHealth,
    lastStreamEventAtMs,
    authExpired,
  } = useWorkbench();
  const control = useControlSnapshot();

  const storageQuery = useQuery({
    queryKey: ['storage-usage', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.storageMaintenanceUsage(signal);
    },
    enabled: Boolean(client),
    refetchInterval: 60_000,
    retry: false,
  });

  const jobsQuery = useQuery({
    queryKey: ['history-jobs-footer', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.historyQueryJobs(20, signal);
    },
    enabled: Boolean(client),
    refetchInterval: 30_000,
    retry: false,
  });

  const status = realtimeStatus;
  const activeJobs = (jobsQuery.data?.items ?? []).filter(
    (j) => j.status === 'RUNNING' || j.status === 'QUEUED',
  ).length;

  const effectiveBytes = storageQuery.data?.sqlite?.effective_db_bytes;
  // No limit in the projection means no percentage, not a guessed 8 GiB.
  const limitBytes = storageQuery.data?.sqlite?.limit_bytes;
  const storagePct = limitBytes ? ratioPercent(effectiveBytes ?? null, limitBytes) : null;

  const rail = realtimeChip({ hasClient: Boolean(client), authExpired, streamHealth, status });
  const account = accountFeedView(status?.private?.state, status?.private?.failure_code);

  return (
    <footer className="h-7 shrink-0 bg-[var(--sidebar)] border-t border-[var(--border)] px-3 flex items-center justify-between gap-3 text-caption text-[var(--muted-foreground)] select-none whitespace-nowrap">
      <div className="flex items-center gap-4 overflow-hidden">
        <button
          type="button"
          onClick={() => setWorkspace('connection')}
          className="flex items-center gap-1.5 shrink-0 text-[var(--foreground)] hover:text-[var(--primary)] transition-colors"
          title="연결 상태 보기"
        >
          <StatusGlyph kind={rail.glyph} label={rail.label} />
          {lastStreamEventAtMs !== null ? <RelativeTime atMs={lastStreamEventAtMs} /> : null}
        </button>

        <StatusGlyph kind={account.glyph} label={account.label} />
        {control.sendUnverified ? (
          <span className="text-[var(--foreground)]" data-testid="footer-control-read">
            <StatusGlyph
              kind="error"
              label={
                <>
                  {control.sendFreshness.kind === 'FAILED' ? '제어 조회 실패 · 갱신' : '제어 갱신'} <RelativeTime atMs={control.sendConfirmedAtMs} />
                </>
              }
            />
          </span>
        ) : (
          <span>
            제어 갱신 <RelativeTime atMs={control.confirmedAtMs} />
          </span>
        )}
        <span className="hidden xl:inline shrink-0 num" data-testid="footer-jobs-read">
          {!client ? (
            '작업 —'
          ) : jobsQuery.isError && jobsQuery.data === undefined ? (
            <StatusGlyph kind="error" label="작업 조회 실패" />
          ) : jobsQuery.isError ? (
            <>
              작업 {activeJobs}건 진행 ·{' '}
              <StatusGlyph kind="stale" label={<>갱신 <RelativeTime atMs={jobsQuery.dataUpdatedAt || null} /></>} />
            </>
          ) : (
            `작업 ${jobsQuery.data ? `${activeJobs}건 진행` : '—'}`
          )}
        </span>
      </div>

      <div className="flex items-center gap-3 shrink-0">
        <button
          type="button"
          data-testid="footer-storage-read"
          onClick={() => setWorkspace('settings')}
          className="hover:text-[var(--foreground)] transition-colors"
        >
          {storageQuery.isError && effectiveBytes === undefined ? (
            <StatusGlyph kind="error" label="DB 조회 실패" />
          ) : (
            <>
              DB{' '}
              {effectiveBytes !== undefined
                ? `${formatBytes(effectiveBytes)} (${storagePct !== null ? `${storagePct.toFixed(1)}%` : '—'})`
                : '—'}
              {storageQuery.isError ? (
                <>
                  {' · '}
                  <StatusGlyph kind="stale" label={<>갱신 <RelativeTime atMs={storageQuery.dataUpdatedAt || null} /></>} />
                </>
              ) : null}
            </>
          )}
        </button>
        <span className="hidden sm:inline">
          {bootstrap
            ? `MCP 127.0.0.1:${bootstrap.publicPort}${bootstrap.tradingMcpEnabled ? ' · trading' : ''}`
            : client
              ? client.getBaseUrl()
              : '미연결'}
        </span>
      </div>
    </footer>
  );
}
