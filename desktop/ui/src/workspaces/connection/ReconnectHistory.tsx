import type { RealtimeReconnectSample } from '@/lib/contracts';
import { formatClock, formatUtcDetail } from '@/lib/decimal';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { formatDurationMs } from './format';

export type StreamReconnect = RealtimeReconnectSample & { stream: 'market' | 'account' };

/** The server sends free text; only codes seen in its status are labelled here. */
const REASON_LABEL: Record<string, string> = {
  PING_TIMEOUT: '응답 시간 초과 (핑)',
  SERVER_CLOSED_1006: '서버가 연결을 비정상 종료 (1006)',
};

/** A known code gets a Korean label with the raw code beside it; an unknown code is shown as sent. */
function ReasonText({ reason }: { reason: string }) {
  const label = REASON_LABEL[reason];
  if (!label) return <>{reason}</>;
  return (
    <>
      {label} <span className="num text-caption text-[var(--meta)]">{reason}</span>
    </>
  );
}

export function ReconnectHistory({
  reconnects,
  unavailable = false,
}: {
  reconnects: StreamReconnect[];
  /** The status read failed: an empty list is unknown, not "no reconnects". */
  unavailable?: boolean;
}) {
  return (
    <div className="p-3 overflow-y-auto scroll-thin space-y-2">
      <div className="flex items-center justify-between text-caption">
        <span className="text-section font-semibold">최근 단절 · 재연결</span>
        <span className="text-[var(--muted-foreground)]">최대 8건 · 시각은 KST</span>
      </div>
      {reconnects.length === 0 ? (
        <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] text-caption text-[var(--muted-foreground)]">
          {unavailable ? '연결 상태를 읽지 못해 재연결 이력을 확인할 수 없습니다. 이력이 없다는 뜻이 아닙니다.' : '기록된 재연결 이력이 없습니다.'}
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
            <div className="text-[var(--foreground)] break-words"><ReasonText reason={sample.reason} /></div>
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
