import { formatClock } from '@/lib/decimal';
import type { ThroughputBucket } from '@/state/workbench';

/**
 * One feed's own throughput. A bar turns red only when that feed's own bucket was
 * disconnected, so healthy market throughput is never painted as a fault by the account feed.
 */
export function ThroughputLane({
  label,
  samples,
  merged = false,
  unavailable = false,
}: {
  label: string;
  samples: ThroughputBucket[];
  merged?: boolean;
  /** The status read failed: absence of samples is unknown, not "no traffic". */
  unavailable?: boolean;
}) {
  const max = Math.max(1, ...samples.map((bucket) => bucket.eventsPerMin));
  const outage = merged ? 'bg-[var(--warn)]/80' : 'bg-[var(--error)]/70';
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between text-caption">
        <span className="font-semibold">{label}</span>
        {samples.length > 0 ? (
          <span className="text-[var(--muted-foreground)] num">
            1분 단위 · 왼쪽이 과거 · 최대 {max}건/분
          </span>
        ) : null}
      </div>
      <div className="h-9 rounded bg-[var(--background)] border border-[var(--border)] px-1.5 py-1 flex items-end gap-0.5">
        {samples.length === 0 ? (
          <div className="w-full h-full flex items-center justify-center text-caption text-[var(--meta)]">
            {unavailable ? '연결 상태를 읽지 못해 수신 이력을 확인할 수 없습니다' : '이 연결의 수신 이력이 없습니다'}
          </div>
        ) : (
          samples.map((bucket, index) => {
            const heightPct = bucket.disconnected
              ? 100
              : Math.max(8, Math.round((bucket.eventsPerMin / max) * 100));
            return (
              <div
                key={`${bucket.atUtc}-${index}`}
                title={`${formatClock(bucket.atUtc)} KST · ${bucket.eventsPerMin}건/분${bucket.disconnected ? ' · 이 연결 단절 구간' : ''}`}
                className={`flex-1 rounded-t-xs ${bucket.disconnected ? outage : 'bg-[var(--primary)]/80'}`}
                style={{ height: `${heightPct}%` }}
              />
            );
          })
        )}
      </div>
    </div>
  );
}
