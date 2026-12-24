import type { ReactNode } from 'react';
import { Radio } from 'lucide-react';
import type { PaperWsBannerDto, RealtimeFeedStatus } from '@/lib/contracts';
import type { QueryStateStatus } from '@/components/ui/QueryState';
import { RelativeTime } from '@/components/ui/RelativeTime';
import { StatusGlyph, type StatusGlyphKind } from '@/components/ui/StatusGlyph';
import { formatAgeSecondsKo, paperWsBannerPresentation } from './paperModel';

interface PaperFeedLineProps {
  status: QueryStateStatus;
  wsBanner: PaperWsBannerDto | null;
  /** Market feed of the latest realtime status; newer than the 30 s overview read. */
  marketFeed: RealtimeFeedStatus | null;
  /** The overview read failed; when a banner exists it is the last known value. */
  isError: boolean;
  dataUpdatedAt: number;
  onOpenConnectionDrawer: () => void;
}

// One feed line, read from the same banner projection as before. It never says "조회 중"
// once the read has failed.
function feedLine(props: PaperFeedLineProps): { glyph: StatusGlyphKind; text: ReactNode; tone: string } {
  const { status, wsBanner, isError, dataUpdatedAt } = props;
  if (status === 'error' && !wsBanner) {
    return { glyph: 'unknown', text: '시세 연결 상태를 확인하지 못했습니다', tone: 'text-[var(--muted-foreground)]' };
  }
  if (!wsBanner) {
    return { glyph: 'progress', text: '시세 연결 상태 조회 중', tone: 'text-[var(--muted-foreground)]' };
  }
  const view = paperWsBannerPresentation(wsBanner);
  // The overview read failed after an earlier success: the banner is the last known value, so it
  // is labelled as such with its age and never keeps the green "수신 중" glyph.
  if (isError) {
    return {
      glyph: 'stale',
      text: (
        <>
          갱신 <RelativeTime atMs={dataUpdatedAt || null} /> · {view.headlineKo} · 새로
          불러오지 못했습니다
        </>
      ),
      tone: 'text-[var(--foreground)]',
    };
  }
  return { glyph: view.glyph, text: view.headlineKo, tone: 'text-[var(--foreground)]' };
}

export function PaperFeedLine(props: PaperFeedLineProps) {
  const { wsBanner, marketFeed, isError, onOpenConnectionDrawer } = props;
  const feed = feedLine(props);
  const bannerView = wsBanner ? paperWsBannerPresentation(wsBanner) : null;
  const traffic = marketFeed ?? wsBanner;
  return (
    <div
      aria-label="실시간 시세 및 단절 자동 복구 상태"
      data-testid="paper-feed-line"
      className="shrink-0 px-4 py-1.5 border-b border-[var(--border)] flex flex-wrap items-center justify-between gap-x-3 gap-y-1"
    >
      <p className={`min-w-0 text-body ${feed.tone}`}>
        <StatusGlyph kind={feed.glyph} label={feed.text} className="items-start [&>span:last-child]:whitespace-normal" />
        {wsBanner && wsBanner.recovery_pages_scanned != null && wsBanner.recovery_page_limit != null ? (
          <span className="num text-[var(--warn)] font-semibold">
            {' '}
            (스캔 {wsBanner.recovery_pages_scanned}/{wsBanner.recovery_page_limit} 페이지)
          </span>
        ) : bannerView && bannerView.tone === 'ok' && !isError ? (
          <span className="text-[var(--muted-foreground)]">
            {' · '}마지막 수신 <span className="num">{formatAgeSecondsKo(traffic?.last_received_at_utc)}</span>
            {' · '}최근 1분 <span className="num">{traffic?.events_last_60s ?? 0}건</span> 유입
          </span>
        ) : null}
      </p>
      <button
        type="button"
        onClick={onOpenConnectionDrawer}
        className="h-6 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] text-caption inline-flex items-center gap-1 shrink-0"
      >
        <Radio className="w-3 h-3 text-[var(--primary)]" />
        <span>연결 상태 보기</span>
      </button>
    </div>
  );
}
