import type { ReactNode } from 'react';
import type { RealtimeFeedStatus } from '@/lib/contracts';
import {
  feedStateGlyph,
  feedStateLabel,
  feedStateTone,
  type FeedKind,
} from '@/lib/connection';
import { formatClock, formatUtcDetail } from '@/lib/decimal';
import { StatusBadge } from '@/components/ui/StatusBadge';
import { FeedRetryLine } from './FeedRetryLine';
import { formatAgeFromUtc, formatDurationMs } from './format';

function FeedRow({ label, value }: { label: string; value: string }) {
  return (
    <div className="flex justify-between gap-2">
      <dt className="text-[var(--muted-foreground)]">{label}</dt>
      <dd className="num">{value}</dd>
    </div>
  );
}

export function FeedKpiCard({
  title,
  kind,
  feed,
  children,
}: {
  title: string;
  kind: FeedKind;
  feed: RealtimeFeedStatus | null | undefined;
  /** Throughput and the feed's own action, drawn inside the card so each feed reads as one unit. */
  children?: ReactNode;
}) {
  const state = feed?.state;
  const received = formatAgeFromUtc(feed?.last_received_at_utc);
  return (
    <div className="p-3 rounded bg-[var(--background)] border border-[var(--border)] space-y-2">
      <div className="flex items-center justify-between gap-2">
        <span className="text-section font-semibold text-[var(--foreground)] truncate">{title}</span>
        <StatusBadge tone={feedStateTone(state)} glyph={feedStateGlyph(state)} mono={false}>
          {feedStateLabel(state, kind, feed?.failure_code)}
        </StatusBadge>
      </div>
      <FeedRetryLine feed={feed} kind={kind} />
      {kind === 'market' && state === 'IDLE' && feed?.subscription_count === 0 ? (
        <p className="text-caption text-[var(--muted-foreground)]">
          구독 중인 시세가 없어 정상 대기 중입니다. 모의투자나 실거래 세션이 시세를 요청하면 자동으로 연결됩니다.
        </p>
      ) : null}
      <dl className={`grid grid-cols-2 gap-x-4 gap-y-1 text-caption ${state === 'STALE' ? 'opacity-70' : ''}`}>
        <FeedRow label="누적 이벤트" value={feed?.received_event_count !== undefined ? feed.received_event_count.toLocaleString() : '—'} />
        <FeedRow label="최근 60초" value={feed?.events_last_60s !== undefined ? `${feed.events_last_60s}건` : '—'} />
        <FeedRow label="단절 / 재연결" value={feed ? `${feed.disconnect_count ?? 0}회 / ${feed.reconnect_count}회` : '—'} />
        <FeedRow label="최근 재연결" value={formatDurationMs(feed?.last_reconnect_duration_ms)} />
        <FeedRow label="유실 메시지" value={feed ? `${feed.dropped_messages}건` : '—'} />
        <FeedRow label="누적 단절" value={formatDurationMs(feed?.total_downtime_ms)} />
        <div className="col-span-2 flex justify-between gap-2 pt-1 border-t border-[var(--border)]">
          <dt className="text-[var(--muted-foreground)] shrink-0">마지막 수신</dt>
          <dd
            className={`num truncate ${received.fresh ? 'text-[var(--ok)] font-semibold' : 'text-[var(--foreground)]'}`}
            title={feed?.last_received_at_utc ? formatUtcDetail(feed.last_received_at_utc) : '미수신'}
          >
            {received.text}
          </dd>
        </div>
        <div className="col-span-2 flex justify-between gap-2 text-[var(--meta)]">
          <dt className="shrink-0">수신 / 대조 시각 (KST)</dt>
          <dd className="num truncate">
            {formatClock(feed?.last_received_at_utc)} / {formatClock(feed?.last_reconciled_at_utc)}
          </dd>
        </div>
      </dl>
      {children}
    </div>
  );
}
