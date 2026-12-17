import type { PaperControl } from './paperModel';

interface PaperUnknownRequestBannerProps {
  request: PaperControl;
  busy: boolean;
  authExpired: boolean;
  readbackNotFound: boolean;
  onReadback: () => void;
  onRetry: () => void;
}

/** Ambiguous write recovery: the server may or may not have applied the last control request. */
export function PaperUnknownRequestBanner({
  request,
  busy,
  authExpired,
  readbackNotFound,
  onReadback,
  onRetry,
}: PaperUnknownRequestBannerProps) {
  return (
    <div className="px-4 pt-2.5 shrink-0">
      <div className="p-2.5 rounded badge-warn flex flex-wrap items-center justify-between gap-2">
        <div className="space-y-0.5">
          <div className="font-semibold">직전 세션 제어 요청의 서버 반영 여부를 확인하지 못했습니다</div>
          <div className="num text-caption">
            요청 ID: {request.request_id} — 다시 조작하기 전에 서버 상태를 동기화하십시오.
          </div>
        </div>
        <div className="flex items-center gap-2">
          <button
            type="button"
            disabled={busy}
            onClick={onReadback}
            className="h-7 px-3 rounded border border-[var(--border-strong)] bg-[var(--card)] text-[var(--foreground)] font-medium"
          >
            서버 상태 재확인
          </button>
          {readbackNotFound && request.action === 'resume' ? (
            <button
              type="button"
              disabled={busy || authExpired}
              onClick={onRetry}
              className="h-7 px-3 rounded badge-info font-medium disabled:opacity-40"
            >
              동일 요청 ID로 재시도
            </button>
          ) : null}
        </div>
      </div>
    </div>
  );
}
