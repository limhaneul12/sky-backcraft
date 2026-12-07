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

export function formatAge(ageSeconds: number): string {
  if (ageSeconds < 60) return `${ageSeconds}초 전`;
  if (ageSeconds < 3600) return `${Math.floor(ageSeconds / 60)}분 전`;
  if (ageSeconds < 86400) return `${Math.floor(ageSeconds / 3600)}시간 전`;
  return `${Math.floor(ageSeconds / 86400)}일 전`;
}

export function RelativeTime({
  atMs,
  warnAfterMs,
  errorAfterMs,
  fallback = '—',
  className = '',
}: {
  /** Epoch milliseconds. */
  atMs: number | null;
  warnAfterMs?: number;
  errorAfterMs?: number;
  fallback?: string;
  className?: string;
}) {
  const now = useNow();
  if (atMs === null || !Number.isFinite(atMs)) {
    return <span className={className}>{fallback}</span>;
  }
  const elapsedMs = Math.max(0, now - atMs);
  const tone =
    errorAfterMs !== undefined && elapsedMs > errorAfterMs
      ? 'text-[var(--error)]'
      : warnAfterMs !== undefined && elapsedMs > warnAfterMs
        ? 'text-[var(--warning)]'
        : '';
  return (
    <time dateTime={new Date(atMs).toISOString()} className={`num whitespace-nowrap ${tone} ${className}`}>
      {formatAge(Math.floor(elapsedMs / 1000))}
    </time>
  );
}
