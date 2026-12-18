import { useNow } from '@/components/ui/RelativeTime';
import type { RealtimeFeedStatus } from '@/lib/contracts';
import { accountFeedView, type FeedKind } from '@/lib/connection';

const AUTH_TERMINAL_TEXT = "자동 재연결을 하지 않습니다. 업비트 API 키와 허용 IP를 확인한 뒤 '계좌 연결 재시작'을 누르십시오";
// Without a server-classified authentication code the cause is not guessed.
const TERMINAL_TEXT: Record<FeedKind, string> = {
  account: "자동 재연결을 하지 않습니다. 연결 상태를 확인한 뒤 '계좌 연결 재시작'을 누르십시오",
  market: '자동 재연결을 하지 않습니다. 서버와 네트워크 상태를 확인하십시오',
};

function Countdown({ retry }: { retry: NonNullable<RealtimeFeedStatus['retry']> }) {
  const now = useNow();
  const at = Date.parse(retry.next_retry_at_utc);
  const seconds = Number.isFinite(at) ? Math.max(0, Math.ceil((at - now) / 1000)) : null;
  // There is no attempt cap, so only the attempt number is shown.
  return (
    <p role="status" className="text-caption text-[var(--primary)] num">
      자동으로 다시 연결하는 중 · {retry.attempt}번째 시도
      {seconds === null ? '' : seconds === 0 ? ' · 곧 시도' : ` · 약 ${seconds}초 뒤`}
    </p>
  );
}

/** What the backend says happens next for a feed: a counted-down retry, or no retry at all. */
export function FeedRetryLine({ feed, kind }: { feed: RealtimeFeedStatus | null | undefined; kind: FeedKind }) {
  if (!feed) return null;
  if (feed.retry) return <Countdown retry={feed.retry} />;
  if (feed.state === 'ERROR') {
    return (
      <p role="status" className="text-caption text-[var(--error-text)]">
        {kind === 'account' && accountFeedView(feed.state, feed.failure_code).hint
          ? AUTH_TERMINAL_TEXT
          : TERMINAL_TEXT[kind]}
      </p>
    );
  }
  return null;
}
