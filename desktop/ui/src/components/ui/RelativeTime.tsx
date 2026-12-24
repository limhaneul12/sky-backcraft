import { useEffect, useState } from 'react';

/** Current time, refreshed on an interval. Only the calling component re-renders. */
export function useNow(intervalMs = 1000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    const timer = window.setInterval(() => setNow(Date.now()), intervalMs);
    return () => window.clearInterval(timer);
  }, [intervalMs]);
  return now;
}

function ageText(ageSeconds: number): string {
  if (ageSeconds < 60) return `${ageSeconds}초`;
  if (ageSeconds < 3600) return `${Math.floor(ageSeconds / 60)}분`;
  if (ageSeconds < 86400) return `${Math.floor(ageSeconds / 3600)}시간`;
  return `${Math.floor(ageSeconds / 86400)}일`;
}

export const formatAge = (ageSeconds: number): string => `${ageText(ageSeconds)} 전`;

const wholeSeconds = (ageMs: number) => Math.max(0, Math.floor(ageMs / 1000));

/** How old a read is, for a chip: "갱신 59초 전". `null` when it never succeeded. */
export const refreshedAgo = (ageMs: number | null): string =>
  ageMs === null ? '갱신 시각을 확인하지 못했습니다' : `갱신 ${formatAge(wholeSeconds(ageMs))}`;

/** How old a read is, for a sentence: "갱신한 지 59초 지났습니다". `null` when it never succeeded. */
export const sinceRefresh = (ageMs: number | null): string =>
  ageMs === null ? '갱신한 시각을 확인하지 못했습니다' : `갱신한 지 ${ageText(wholeSeconds(ageMs))} 지났습니다`;

export function RelativeTime({
  atMs,
  warnAfterMs,
  fallback = '—',
  className = '',
}: {
  /** Epoch milliseconds. */
  atMs: number | null;
  warnAfterMs?: number;
  fallback?: string;
  className?: string;
}) {
  const now = useNow();
  if (atMs === null || !Number.isFinite(atMs)) {
    return <span className={className}>{fallback}</span>;
  }
  const elapsedMs = Math.max(0, now - atMs);
  const tone = warnAfterMs !== undefined && elapsedMs > warnAfterMs ? 'text-[var(--warning)]' : '';
  return (
    <time dateTime={new Date(atMs).toISOString()} className={`num whitespace-nowrap ${tone} ${className}`}>
      {formatAge(Math.floor(elapsedMs / 1000))}
    </time>
  );
}
