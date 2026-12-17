import { memo } from 'react';
import { RefreshCw, ShieldCheck } from 'lucide-react';
import { switchValueNote, type SendBadge } from '@/lib/liveops/sendState';
import { ErrorBanner, StatusBadge } from '@/components/ui/Primitives';

/**
 * Where the send state was read from, with the source names the server gave. Those names are
 * identifiers, so the line lives under "자세히", not in the header.
 */
export function SendEvidenceLine({
  sendBadge,
  evidence,
}: {
  sendBadge: SendBadge;
  evidence: { text: string; inferred: boolean } | null;
}) {
  if (!evidence) return null;
  return (
    <p
      data-testid="send-evidence"
      data-inferred={evidence.inferred ? 'true' : 'false'}
      className={`px-3 py-1 border-b border-[var(--border)] text-caption ${evidence.inferred ? 'text-[var(--warn)]' : 'text-[var(--meta)]'}`}
    >
      {sendBadge.kind === 'latched' ? `${switchValueNote(sendBadge.send)} · ` : ''}
      {evidence.text}
    </p>
  );
}

interface LiveWorkspaceHeaderProps {
  sendBadge: SendBadge;
  showAccountShortcut: boolean;
  onOpenAccountTab: () => void;
  onRefresh: () => void;
  unknownRequestId: string | null;
  busy: boolean;
  onReadbackRecovery: () => void;
  errorMsg: string | null;
}

export const LiveWorkspaceHeader = memo(function LiveWorkspaceHeader({
  sendBadge,
  showAccountShortcut,
  onOpenAccountTab,
  onRefresh,
  unknownRequestId,
  busy,
  onReadbackRecovery,
  errorMsg,
}: LiveWorkspaceHeaderProps) {
  const showUnknownGlyph =
    sendBadge.kind === 'unknown' ||
    sendBadge.kind === 'disagree' ||
    sendBadge.kind === 'settling';

  return (
    <>
      {/* Workspace Identity Header: Strictly LIVE Real-Investment & Upbit Account */}
      <div className="shrink-0 h-11 px-3 bg-[var(--content)] border-b border-[var(--border)] flex items-center justify-between gap-2 text-caption">
        <div className="flex items-center gap-2 min-w-0">
          <ShieldCheck className="w-4 h-4 text-[var(--primary)] shrink-0" />
          <h1 className="text-section font-semibold truncate">실투자 (Upbit 실계좌 LIVE)</h1>
          <span
            data-testid="send-badge"
            data-kind={sendBadge.kind}
            className="inline-flex shrink-0 whitespace-nowrap"
          >
            <StatusBadge
              tone={sendBadge.tone}
              glyph={showUnknownGlyph ? 'unknown' : undefined}
              mono={false}
            >
              {showUnknownGlyph ? `LIVE · ${sendBadge.label}` : sendBadge.label}
            </StatusBadge>
          </span>
          {sendBadge.detail ? (
            <span
              data-testid="send-badge-detail"
              className={`min-w-0 truncate text-caption ${
                sendBadge.kind === 'disagree'
                  ? 'shrink-0 whitespace-nowrap text-[var(--warn)] font-semibold'
                  : 'text-[var(--muted-foreground)]'
              }`}
            >
              {sendBadge.detail}
            </span>
          ) : null}
        </div>
        <div className="flex items-center gap-1.5 shrink-0">
          {showAccountShortcut ? (
            <button
              type="button"
              onClick={onOpenAccountTab}
              className="h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] text-caption"
            >
              Upbit 실계좌 조회
            </button>
          ) : null}
          <button
            type="button"
            onClick={onRefresh}
            className="h-7 px-2 rounded border border-[var(--border-strong)] bg-[var(--background)] hover:border-[var(--primary)] inline-flex items-center gap-1 text-caption"
            title="실투자 세션 새로고침"
          >
            <RefreshCw className="w-3 h-3" />
            <span>새로고침</span>
          </button>
        </div>
      </div>

      {unknownRequestId ? (
        <div className="shrink-0 px-3 py-1.5 border-b border-[var(--border)] badge-warn flex items-center justify-between gap-2 text-caption">
          <span>
            직전 요청의 서버 반영 여부를 아직 확인하지 못했습니다. 원문 식별자는 근거 패널에 기록되었습니다.
          </span>
          <button
            type="button"
            disabled={busy}
            onClick={onReadbackRecovery}
            className="h-7 px-2.5 rounded border border-[var(--border-strong)] bg-[var(--card)] text-[var(--foreground)] shrink-0"
          >
            영수증 재조회
          </button>
        </div>
      ) : null}

      {errorMsg ? (
        <div className="shrink-0 px-3 py-1.5 border-b border-[var(--border)]">
          <ErrorBanner message={errorMsg} />
        </div>
      ) : null}
    </>
  );
});
