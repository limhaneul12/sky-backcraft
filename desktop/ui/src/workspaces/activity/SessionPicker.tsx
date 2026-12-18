import type { AutomationSessionView } from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { labelOfSessionState } from '@/lib/liveops/labels';

/** A session that is no longer going to trade. Only these fold away; a faulted one stays in view. */
export function isEndedSession(session: AutomationSessionView): boolean {
  return session.state === 'STOPPED' || session.state === 'BLOCKED_APPROVAL';
}

function SessionChip({
  session,
  selected,
  onSelect,
}: {
  session: AutomationSessionView;
  selected: boolean;
  onSelect: (sessionId: string) => void;
}) {
  const ended = isEndedSession(session);
  return (
    <button
      type="button"
      aria-pressed={selected}
      onClick={() => onSelect(session.session_id)}
      title={session.session_id}
      className={`h-9 px-3 rounded border text-left inline-flex items-center gap-2 ${
        selected
          ? 'border-[var(--primary)] bg-[var(--elevated)]'
          : 'border-[var(--border)] bg-[var(--card)] hover:border-[var(--border-strong)]'
      }`}
    >
      <span className="font-semibold">{session.market}</span>
      <span className="text-caption text-[var(--muted-foreground)]">{session.decision_interval}</span>
      {/* An ended session says so in words only: it carries no mode or send badge. */}
      <span className={`text-caption ${ended ? 'text-[var(--meta)]' : 'text-[var(--foreground)]'}`}>
        {labelOfSessionState(session.state)}
      </span>
      <span className="num text-caption text-[var(--meta)]">
        {formatClock(session.created_at_utc)} · 체결 {session.fill_count}건
      </span>
    </button>
  );
}

export function SessionPicker({
  sessions,
  selectedId,
  onSelect,
}: {
  /** Newest first, LIVE only. */
  sessions: readonly AutomationSessionView[];
  selectedId: string | null;
  onSelect: (sessionId: string) => void;
}) {
  const current = sessions.filter((session) => !isEndedSession(session));
  const ended = sessions.filter(isEndedSession);
  return (
    <nav aria-label="실투자 세션" className="space-y-2">
      <div className="flex flex-wrap items-center gap-2">
        {current.length === 0 ? (
          <span className="text-body text-[var(--muted-foreground)]">지금 운용 중인 세션이 없습니다</span>
        ) : (
          current.map((session) => (
            <SessionChip
              key={session.session_id}
              session={session}
              selected={session.session_id === selectedId}
              onSelect={onSelect}
            />
          ))
        )}
      </div>
      {ended.length > 0 ? (
        <details
          // Folded unless the selected session is one of them, so the selection is never hidden.
          open={ended.some((session) => session.session_id === selectedId) || undefined}
          className="text-body"
        >
          <summary className="cursor-pointer text-[var(--muted-foreground)] select-none">
            종료된 세션 {ended.length}개
          </summary>
          <div className="mt-2 flex flex-wrap items-center gap-2">
            {ended.map((session) => (
              <SessionChip
                key={session.session_id}
                session={session}
                selected={session.session_id === selectedId}
                onSelect={onSelect}
              />
            ))}
          </div>
        </details>
      ) : null}
    </nav>
  );
}
