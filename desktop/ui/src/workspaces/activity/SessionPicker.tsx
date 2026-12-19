import { useEffect, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { ChevronDown, ChevronRight } from 'lucide-react';
import type { AutomationSessionState, AutomationSessionView } from '@/lib/contracts';
import { labelOfSessionState } from '@/lib/liveops/labels';
import { StatusBadge, type BadgeTone } from '@/components/ui/Primitives';
import type { StatusGlyphKind } from '@/components/ui/StatusGlyph';
import { RelativeTime } from '@/components/ui/RelativeTime';
import { attentionReason, sessionGroup, type SessionGroup } from '../now/mode';
import { intervalLabel } from '../liveops/SessionHeader';

/** A session that is no longer going to trade: only STOPPED, the same rule as 홈. */
export function isEndedSession(session: Pick<AutomationSessionView, 'state'>): boolean {
  return sessionGroup(session) === 'ended';
}

const STATE_TONE: Partial<Record<AutomationSessionState, BadgeTone>> = {
  RUNNING: 'ok',
  NEEDS_RECONCILIATION: 'warn',
  FAULTED: 'err',
};

export const sessionStateTone = (state: AutomationSessionState): BadgeTone => STATE_TONE[state] ?? 'muted';

const STATE_GLYPH: Record<string, StatusGlyphKind> = {
  RUNNING: 'ok',
  PAUSED: 'off',
  STOPPED: 'off',
  NEEDS_RECONCILIATION: 'warn',
  RECOVERY_REQUIRED: 'warn',
  FAULTED: 'error',
  BLOCKED_APPROVAL: 'blocked',
};

/** Glyph for a session state from either world; an unrecognised code reads as unknown. */
export const stateGlyph = (state: string): StatusGlyphKind => STATE_GLYPH[state] ?? 'unknown';

/**
 * A status badge in the row's bounded slot: one line from a closed vocabulary, never wider than
 * the slot. The raw server code, when the label had to fall back, is in the hover text and in the
 * detail pane.
 */
export function RowBadge({ tone, glyph, label, title }: { tone: BadgeTone; glyph: StatusGlyphKind; label: string; title?: string }) {
  return (
    <StatusBadge tone={tone} glyph={glyph} mono={false} title={title} className="max-w-full overflow-hidden">
      <span className="truncate">{label}</span>
    </StatusBadge>
  );
}

/**
 * The row both session lists share, so a live session and a paper session read the same way.
 * Line 1 market, interval and status badge; line 2 the policy; line 3 one signed key figure, the
 * fill count and the age of the last update. A session that needs a look adds its reason.
 */
export function SessionRow({
  id,
  selected,
  onSelect,
  title,
  market,
  interval,
  badge,
  strategy,
  figure,
  fills,
  updatedAtMs,
  reason,
}: {
  id: string;
  selected: boolean;
  onSelect: (sessionId: string) => void;
  /** Hover text: everything the row truncates, plus the id. */
  title: string;
  market: string;
  interval: string;
  badge: ReactNode;
  /** `null` when the source gave no name; the row says so rather than leaving a gap. */
  strategy: string | null;
  /** One labelled signed figure; omitted when the list read carries none. */
  figure?: ReactNode;
  /** `null` when the count is not known (never shown as 0). */
  fills: number | null;
  /** When the session last reported, epoch ms; `null` when the read has no such time. */
  updatedAtMs: number | null;
  /** Why the session is in the attention group, in one line. */
  reason?: string | null;
}) {
  return (
    <button
      type="button"
      data-session-id={id}
      data-selected={selected}
      aria-pressed={selected}
      title={title}
      onClick={() => onSelect(id)}
      className="session-card w-full text-left px-2.5 py-1.5 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] flex flex-col gap-0.5"
    >
      <span className="flex items-center justify-between gap-2 min-w-0">
        <span className="min-w-0 truncate">
          <span className="font-semibold text-[var(--foreground)] num">{market}</span>{' '}
          <span className="text-caption text-[var(--muted-foreground)]">{interval}</span>
        </span>
        {/* Bounded: the market name always keeps at least half the line. */}
        <span className="flex min-w-0 max-w-[50%] shrink-0 justify-end">{badge}</span>
      </span>
      {strategy ? (
        <span className="text-caption text-[var(--foreground)] truncate">{strategy}</span>
      ) : (
        <span className="text-caption text-[var(--meta)] truncate">전략 이름을 받지 못했습니다</span>
      )}
      {reason ? <span className="text-caption text-[var(--warn)] truncate">{reason}</span> : null}
      <span className="flex items-baseline gap-2 text-caption min-w-0">
        {figure ? <span className="num truncate">{figure}</span> : null}
        <span className="num text-[var(--muted-foreground)] whitespace-nowrap">
          {fills === null ? '체결 —' : `체결 ${fills}건`}
        </span>
        <span className="ml-auto num text-[var(--meta)] whitespace-nowrap">
          {updatedAtMs === null ? '갱신 —' : <>갱신 <RelativeTime atMs={updatedAtMs} /></>}
        </span>
      </span>
    </button>
  );
}

const ROW_KEYS: Record<string, 1 | -1> = { ArrowDown: 1, ArrowUp: -1, j: 1, k: -1, J: 1, K: -1 };

/**
 * The list frame shared by 실거래 and 모의투자, grouped as on 홈: 확인 필요 first, then running,
 * then ended in a group that is closed until opened (it opens by itself when the selection is in
 * it). Up/Down and J/K move the selection while a row has focus.
 */
export function SessionList<T>({
  title,
  label,
  items,
  idOf,
  groupOf,
  selectedId,
  runningLabel,
  noRunningText,
  renderRow,
  whenEmpty,
  countText,
}: {
  title: string;
  label: string;
  items: readonly T[];
  idOf: (item: T) => string;
  groupOf: (item: T) => SessionGroup;
  selectedId: string | null;
  runningLabel: string;
  noRunningText: string;
  renderRow: (item: T, selected: boolean, group: SessionGroup) => ReactNode;
  /** Shown instead of the groups while there is nothing to list (loading, failed, empty). */
  whenEmpty?: ReactNode;
  /** Replaces the row count while the list is not known yet (a count of 0 would read as empty). */
  countText?: string;
}) {
  const navRef = useRef<HTMLElement>(null);
  const attention = items.filter((item) => groupOf(item) === 'attention');
  const running = items.filter((item) => groupOf(item) === 'running');
  const ended = items.filter((item) => groupOf(item) === 'ended');
  const [endedOpen, setEndedOpen] = useState(false);
  const selectedIsEnded = ended.some((item) => idOf(item) === selectedId);
  useEffect(() => {
    if (selectedIsEnded) setEndedOpen(true);
  }, [selectedIsEnded, selectedId]);

  const move = (event: KeyboardEvent<HTMLElement>) => {
    const step = ROW_KEYS[event.key];
    if (!step || event.metaKey || event.ctrlKey || event.altKey) return;
    const rows = Array.from(navRef.current?.querySelectorAll<HTMLButtonElement>('button[data-session-id]') ?? []);
    const at = rows.findIndex((row) => row === document.activeElement);
    const next = rows[at + step];
    if (at < 0 || !next) return;
    event.preventDefault();
    next.focus();
    next.click();
  };
  const rows = (list: readonly T[], group: SessionGroup) =>
    list.map((item) => <div key={idOf(item)}>{renderRow(item, idOf(item) === selectedId, group)}</div>);
  const heading = 'px-0.5 text-caption font-medium text-[var(--muted-foreground)]';

  return (
    <aside className="w-72 shrink-0 border-r border-[var(--border)] bg-[var(--content)] flex flex-col overflow-hidden">
      <div className="h-9 px-3 border-b border-[var(--border)] flex items-center justify-between">
        <h2 className="font-semibold">{title}</h2>
        <span className="num text-[var(--muted-foreground)]">{countText ?? `${items.length}건`}</span>
      </div>
      <nav ref={navRef} aria-label={label} onKeyDown={move} className="flex-1 overflow-y-auto scroll-thin p-2 space-y-2.5">
        {items.length === 0 && whenEmpty ? (
          whenEmpty
        ) : (
          <>
            {attention.length > 0 ? (
              <section aria-label="확인 필요" className="space-y-1">
                <h3 className={`${heading} text-[var(--warn)]`}>
                  확인 필요 <span className="num">{attention.length}</span>
                </h3>
                {rows(attention, 'attention')}
              </section>
            ) : null}
            <section aria-label={runningLabel} className="space-y-1">
              <h3 className={heading}>
                {runningLabel} <span className="num">{running.length}</span>
              </h3>
              {running.length === 0 ? <p className="px-0.5 text-caption text-[var(--meta)]">{noRunningText}</p> : rows(running, 'running')}
            </section>
            {ended.length > 0 ? (
              <section aria-label="종료" className="space-y-1">
                <button
                  type="button"
                  data-ended-toggle
                  aria-expanded={endedOpen}
                  onClick={() => setEndedOpen((open) => !open)}
                  className="w-full flex items-center gap-1 px-0.5 py-0.5 text-caption font-medium text-[var(--muted-foreground)] hover:text-[var(--foreground)]"
                >
                  {endedOpen ? <ChevronDown className="w-3.5 h-3.5" aria-hidden="true" /> : <ChevronRight className="w-3.5 h-3.5" aria-hidden="true" />}
                  종료 <span className="num">{ended.length}</span>
                  {endedOpen ? null : <span className="font-normal text-[var(--meta)]">· 눌러서 펼치기</span>}
                </button>
                {endedOpen ? rows(ended, 'ended') : null}
              </section>
            ) : null}
          </>
        )}
      </nav>
    </aside>
  );
}

/** 실거래 sessions. The list read gives market, interval, state, fills and update time; no P&L. */
export function SessionPicker({
  sessions,
  selectedId,
  strategyNames,
  onSelect,
}: {
  /** Newest first, LIVE only. */
  sessions: readonly AutomationSessionView[];
  selectedId: string | null;
  /** Names the last read carried, by session id; a session without one says so. */
  strategyNames: ReadonlyMap<string, string>;
  onSelect: (sessionId: string) => void;
}) {
  return (
    <SessionList
      title="실거래 세션"
      label="실거래 세션"
      items={sessions}
      idOf={(session) => session.session_id}
      groupOf={sessionGroup}
      selectedId={selectedId}
      runningLabel="운용 중"
      noRunningText="지금 운용 중인 세션이 없습니다"
      renderRow={(session, selected, group) => {
        const name = strategyNames.get(session.session_id) ?? null;
        const updated = Date.parse(session.updated_at_utc);
        return (
          <SessionRow
            id={session.session_id}
            selected={selected}
            onSelect={onSelect}
            title={[`${session.market} ${intervalLabel(session.decision_interval)}`, name, `상태 ${session.state}`, session.session_id].filter(Boolean).join('\n')}
            market={session.market}
            interval={intervalLabel(session.decision_interval)}
            badge={
              <RowBadge
                tone={sessionStateTone(session.state)}
                glyph={stateGlyph(session.state)}
                label={labelOfSessionState(session.state)}
                title={`서버 상태 ${session.state}`}
              />
            }
            strategy={name}
            figure={
              // An attention row already names unresolved orders in its reason.
              session.unresolved_order_count > 0 && group !== 'attention' ? (
                <span className="text-[var(--warn)]">미해결 주문 {session.unresolved_order_count}건</span>
              ) : undefined
            }
            fills={session.fill_count}
            updatedAtMs={Number.isFinite(updated) ? updated : null}
            reason={group === 'attention' ? attentionReason(session) : null}
          />
        );
      }}
    />
  );
}
