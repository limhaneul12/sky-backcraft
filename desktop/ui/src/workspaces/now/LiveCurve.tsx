import { useQuery } from '@tanstack/react-query';
import { MoneyValue } from '@/components/ui/Primitives';
import { deriveQueryStatus, QueryState } from '@/components/ui/QueryState';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { useWorkbench } from '@/state/workbench';
import { useNow } from '@/components/ui/RelativeTime';
import { PnlWaveform } from './PnlWaveform';
import { heldStaleText, todayKstAt, WAVEFORM_REFRESH_MS } from './waveformRead';

const HEIGHT = 280;

/**
 * The LIVE book's daily curve: realized P&L only, net of fees. It is its own read and its own key, never
 * merged or summed with the paper book. When the server withholds the book there is no chart and no
 * zero, only the server's reason.
 */
export function LiveCurve() {
  const { client, authExpired, balanceMasked } = useWorkbench();
  const query = useQuery({
    queryKey: ['pnl-waveform-live', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.fetchPnlWaveform({ days: 14, book: 'LIVE' }, signal);
    },
    enabled: Boolean(client) && !authExpired,
    refetchInterval: WAVEFORM_REFRESH_MS,
    retry: false,
  });
  const data = query.data;
  const unavailable = data?.unavailable === true;
  const days = unavailable ? [] : (data?.days ?? []);
  const status = deriveQueryStatus({ isPending: query.isPending, isError: query.isError, hasData: Boolean(data), isEmpty: false });
  const nowMs = useNow();
  const todayKst = todayKstAt(nowMs);
  const heldStale = heldStaleText(query, Boolean(data), nowMs);
  const today = days.find((day) => day.day_kst === todayKst);
  const note = data?.note_ko?.trim() || null;

  return (
    <div className="min-w-0 xl:pl-6 xl:border-l border-[var(--border)]" data-testid="live-curve">
      <div className="flex flex-wrap items-baseline gap-x-3">
        <h3 className="text-section font-semibold">일별 실현 손익</h3>
        <p className="text-caption text-[var(--muted-foreground)]">실현 손익만 · 보유 중 평가 변동 제외</p>
        {!unavailable && days.length > 0 ? (
          <p className="ml-auto flex items-center gap-3 text-body text-[var(--muted-foreground)]">
            <span className="flex items-center gap-1.5">
              <span aria-hidden="true" className="inline-block h-2 w-2 rounded-full bg-[var(--dir-up)]" />
              매수
            </span>
            <span className="flex items-center gap-1.5">
              <span aria-hidden="true" className="inline-block h-2 w-2 rounded-full bg-[var(--dir-down)]" />
              매도
            </span>
          </p>
        ) : null}
      </div>
      {unavailable ? (
        <div className="mt-2 space-y-1.5" data-testid="live-curve-unavailable">
          <StatusGlyph kind="unknown" label="실거래 손익 곡선을 확인하지 못했습니다" className="text-body font-semibold" />
          {note ? <p className="text-body text-[var(--muted-foreground)]">{note}</p> : null}
          <p className="text-caption text-[var(--meta)]">값을 만들 수 없는 동안에는 0으로 그리지 않습니다. 5분마다 다시 읽습니다.</p>
        </div>
      ) : (
        <QueryState status={status} subject="실거래 손익 곡선" hasData={Boolean(data)} error={query.error} onRetry={() => void query.refetch()} skeletonRows={3}>
          {days.length === 0 ? (
            <div className="mt-2 space-y-1 text-[var(--muted-foreground)]">
              <p>실현 손익 기록이 아직 없습니다. 매도 체결이 확정되면 하루에 한 줄씩 쌓입니다.</p>
              {note ? <p className="text-body">{note}</p> : null}
            </div>
          ) : (
            <>
              {heldStale ? (
                <p className="mt-1 text-body">
                  <StatusGlyph kind="stale" label={heldStale} />
                </p>
              ) : null}
              <p className={`mt-1 text-body text-[var(--muted-foreground)] ${heldStale ? 'opacity-60' : ''}`}>
                오늘{' '}
                {today && today.fills.length > 0 ? (
                  <span className="text-section font-semibold">
                    <MoneyValue value={today.pnl_krw} signed colored />
                  </span>
                ) : (
                  heldStale ? '확인하지 못했습니다' : '체결이 없습니다'
                )}
              </p>
              <PnlWaveform days={days} todayKst={todayKst} masked={balanceMasked} height={HEIGHT} />
            </>
          )}
        </QueryState>
      )}
      {note && !unavailable && days.length > 0 ? (
        <details className="mt-1 text-caption text-[var(--muted-foreground)]">
          <summary className="cursor-pointer truncate">{note}</summary>
          <p className="mt-1">{note}</p>
        </details>
      ) : null}
    </div>
  );
}
