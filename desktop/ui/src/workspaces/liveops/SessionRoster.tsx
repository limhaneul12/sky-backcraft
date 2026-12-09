import type React from 'react';
import { useRef, useState } from 'react';
import { rosterDensity, type RosterRowModel } from '@/lib/liveops/roster';
import { QueryState } from '@/components/ui/QueryState';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { intervalLabel, ModeBadge, SessionStateLabel } from './SessionHeader';

export interface SessionRosterProps {
  /** Already filtered to LIVE and ordered anomaly-first by backend. */
  rows: RosterRowModel[];
  selectedSessionId: string | null;
  onSelect: (sessionId: string) => void;
  /** Evidence panel open: 48px ticker column. */
  collapsed: boolean;
  /** Optional filter controls, hidden when collapsed. */
  toolbar?: React.ReactNode;
  loading?: boolean;
  failed?: boolean;
  onRetry?: () => void;
  /**
   * The server's `roster_truncated`: true when more LIVE sessions exist than were returned, `null`
   * when the server did not say (an older server), `undefined` to make no statement at all.
   */
  truncated?: boolean | null;
}

export const ROSTER_TRUNCATED_TEXT = '실거래 세션이 더 있습니다. 진행 중인 세션을 먼저, 100개까지만 표시합니다.';
export const ROSTER_COMPLETENESS_UNKNOWN_TEXT = '세션 목록이 전부인지 서버가 알려주지 않았습니다.';

const ticker = (market: string) => market.split('-')[1] ?? market;

export function SessionRoster({
  rows,
  selectedSessionId,
  onSelect,
  collapsed,
  toolbar,
  loading = false,
  failed = false,
  onRetry,
  truncated,
}: SessionRosterProps) {
  const density = rosterDensity(rows.length);
  const buttons = useRef<Array<HTMLButtonElement | null>>([]);
  const [focusIndex, setFocusIndex] = useState<number | null>(null);
  const selectedIndex = rows.findIndex((row) => row.session.session_id === selectedSessionId);
  const tabStop =
    focusIndex !== null && focusIndex < rows.length ? focusIndex : Math.max(0, selectedIndex);

  const handleKeyDown = (event: React.KeyboardEvent, index: number) => {
    const next =
      event.key === 'ArrowDown'
        ? Math.min(rows.length - 1, index + 1)
        : event.key === 'ArrowUp'
          ? Math.max(0, index - 1)
          : event.key === 'Home'
            ? 0
            : event.key === 'End'
              ? rows.length - 1
              : null;
    if (next === null) return;
    event.preventDefault();
    buttons.current[next]?.focus();
  };

  return (
    <nav
      aria-label="실투자 세션"
      className={`${collapsed ? 'w-12' : 'w-60'} shrink-0 flex flex-col min-h-0 border-r border-[var(--border)] bg-[var(--content)]`}
    >
      <div className="h-11 shrink-0 flex items-center justify-between gap-1 px-2 border-b border-[var(--border)]">
        {collapsed ? (
          <span className="w-full text-center text-caption font-semibold num text-[var(--muted-foreground)]">
            LIVE
          </span>
        ) : (
          <span className="text-section font-semibold truncate">
            실투자 세션{' '}
            <span className="num font-normal text-[var(--muted-foreground)]">
              {rows.length}
              {truncated === true ? '+' : ''}
            </span>
          </span>
        )}
      </div>

      {truncated === true ? (
        collapsed ? (
          <p data-testid="roster-truncated" className="shrink-0 py-0.5 text-center text-[var(--warn)]">
            <StatusGlyph kind="warn" label={<span className="sr-only">{ROSTER_TRUNCATED_TEXT}</span>} className="!gap-0" />
          </p>
        ) : (
          <p data-testid="roster-truncated" className="shrink-0 px-2 py-1 text-caption text-[var(--warn)] border-b border-[var(--border)]">
            <StatusGlyph kind="warn" label={ROSTER_TRUNCATED_TEXT} className="items-start [&>span:last-child]:whitespace-normal" />
          </p>
        )
      ) : truncated === null && !collapsed ? (
        <p data-testid="roster-completeness-unknown" className="shrink-0 px-2 py-1 text-caption text-[var(--meta)] border-b border-[var(--border)]">
          {ROSTER_COMPLETENESS_UNKNOWN_TEXT}
        </p>
      ) : null}

      {!collapsed && toolbar ? <div className="shrink-0 px-2 py-1 border-b border-[var(--border)]">{toolbar}</div> : null}
      {!collapsed && density.lines === 1 ? (
        <div className="shrink-0 px-2 py-0.5 text-right text-caption text-[var(--meta)] border-b border-[var(--border)]">
          체결 · 미확정
        </div>
      ) : null}

      {rows.length === 0 ? (
        collapsed ? null : (
          <div className="p-2">
            <QueryState
              status={failed ? 'error' : loading ? 'loading' : 'empty'}
              subject="세션 목록"
              onRetry={onRetry}
              skeletonRows={2}
              empty={{ title: '실투자 세션 없음', description: '등록된 실투자(LIVE) 세션이 없습니다.' }}
            />
          </div>
        )
      ) : (
        <>
          {failed && !collapsed ? (
            <p className="shrink-0 px-2 py-1 text-caption text-[var(--warn)]">
              <StatusGlyph kind="stale" label="목록 갱신 실패 · 마지막 값" />
            </p>
          ) : null}
          <ul className="flex-1 min-h-0 overflow-y-auto scroll-thin">
            {rows.map((row, index) => {
              const { session, statusView } = row;
              const selected = session.session_id === selectedSessionId;
              const metrics = `체결 ${session.fill_count}건, 미확정 ${session.unresolved_order_count}건`;
              const name = `${session.market} ${intervalLabel(session.decision_interval)} · ${statusView.combinedLabel} · ${metrics}`;
              return (
                <li key={session.session_id} className="border-b border-[var(--border)]">
                  <button
                    ref={(node) => {
                      buttons.current[index] = node;
                    }}
                    type="button"
                    tabIndex={index === tabStop ? 0 : -1}
                    aria-current={selected ? 'true' : undefined}
                    aria-label={name}
                    title={name}
                    data-density={density.density}
                    onFocus={() => setFocusIndex(index)}
                    onKeyDown={(event) => handleKeyDown(event, index)}
                    onClick={() => onSelect(session.session_id)}
                    style={{ height: collapsed ? 32 : density.rowHeightPx }}
                    className={`w-full text-left text-body ${selected ? 'row-marked-tint' : 'hover:bg-[var(--card)]'} ${
                      collapsed ? 'px-0 flex items-center justify-center gap-0.5' : 'px-2 flex flex-col justify-center'
                    }`}
                  >
                    {collapsed ? (
                      <>
                        {statusView.glyph ? (
                          <StatusGlyph
                            kind={statusView.glyph}
                            label={<span className="sr-only">{statusView.stateLabel}</span>}
                            className="!gap-0"
                          />
                        ) : null}
                        <span className="num text-caption font-semibold">{ticker(session.market)}</span>
                      </>
                    ) : density.lines === 1 ? (
                      <span className="w-full flex items-center gap-1.5 min-w-0">
                        <span className="num font-semibold shrink-0">{ticker(session.market)}</span>
                        <ModeBadge status={statusView} />
                        <span className="min-w-0 truncate text-caption">
                          <SessionStateLabel status={statusView} />
                        </span>
                        <span className="num ml-auto shrink-0 text-caption">
                          {session.fill_count} · {session.unresolved_order_count}
                        </span>
                      </span>
                    ) : (
                      <>
                        <span className="w-full flex items-baseline justify-between gap-1">
                          <span className="truncate">
                            <span className="num font-semibold">{ticker(session.market)}</span>{' '}
                            <span className="text-caption text-[var(--muted-foreground)]">
                              {intervalLabel(session.decision_interval)}
                            </span>
                          </span>
                          <span className="num shrink-0 text-caption text-[var(--muted-foreground)]">
                            체결 {session.fill_count} · 미확정 {session.unresolved_order_count}
                          </span>
                        </span>
                        <span className="w-full flex items-center gap-1.5 min-w-0 text-caption">
                          <ModeBadge status={statusView} />
                          <SessionStateLabel status={statusView} />
                        </span>
                      </>
                    )}
                  </button>
                </li>
              );
            })}
          </ul>
        </>
      )}
    </nav>
  );
}
