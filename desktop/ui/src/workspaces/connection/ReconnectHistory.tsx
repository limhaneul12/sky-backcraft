import type { RealtimeReconnectSample } from '@/lib/contracts';
import { formatClock, formatUtcDetail } from '@/lib/decimal';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { formatDurationMs } from './format';

export type StreamReconnect = RealtimeReconnectSample & { stream: 'market' | 'account' };

export function ReconnectHistory({ reconnects }: { reconnects: StreamReconnect[] }) {
  return (
    <div className="p-3 overflow-y-auto scroll-thin space-y-2">
      <div className="flex items-center justify-between text-caption">
        <span className="text-section font-semibold">최근 단절 · 재연결</span>
        <span className="text-[var(--muted-foreground)]">최대 8건 · 시각은 KST</span>
      </div>
      {reconnects.length === 0 ? (
        <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] text-caption text-[var(--muted-foreground)]">
          기록된 재연결 이력이 없습니다.
        </div>
      ) : (
        reconnects.map((sample, idx) => (
          <div
            key={`${sample.stream}-${sample.disconnected_at_utc}-${idx}`}
            className="p-2 rounded bg-[var(--background)] border border-[var(--border)] space-y-1 text-caption"
          >
            <div className="flex items-center justify-between">
              <StatusBadge tone={sample.stream === 'account' ? 'info' : 'muted'} mono={false}>
                {sample.stream === 'account' ? '계좌' : '시세'}
              </StatusBadge>
              <span className="num text-[var(--warn)]">{formatDurationMs(sample.duration_ms)}</span>
            </div>
            <div className="text-[var(--foreground)] break-words">{sample.reason}</div>
            <div
              className="num text-[var(--muted-foreground)]"
              title={`${formatUtcDetail(sample.disconnected_at_utc)} → ${formatUtcDetail(sample.reconnected_at_utc)}`}
            >
              {formatClock(sample.disconnected_at_utc)} → {formatClock(sample.reconnected_at_utc)}
            </div>
          </div>
        ))
      )}
    </div>
  );
}
