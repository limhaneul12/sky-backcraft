import type { PaperSessionOverviewDto } from '@/lib/contracts';
import { OverflowMenu, type OverflowMenuItem } from '@/components/ui/OverflowMenu';
import { QueryState, type QueryStateStatus } from '@/components/ui/QueryState';
import { StatusBadge } from '@/components/ui/Primitives';
import { ROSTER_MENU_LABEL, toBadgeTone } from './paperModel';

interface PaperRosterProps {
  entries: PaperSessionOverviewDto[];
  /** False until the overview has loaded once: counts and the menu stay hidden. */
  loaded: boolean;
  status: QueryStateStatus;
  activeSessionId: string | null;
  activeCount: number;
  stoppedCount: number;
  menu: OverflowMenuItem[];
  onSelect: (sessionId: string) => void;
  onRetry: () => void;
}

export function PaperRoster({
  entries,
  loaded,
  status,
  activeSessionId,
  activeCount,
  stoppedCount,
  menu,
  onSelect,
  onRetry,
}: PaperRosterProps) {
  return (
    <aside className="w-64 shrink-0 border-r border-[var(--border)] bg-[var(--content)] flex flex-col overflow-hidden">
      <div className="h-9 px-3 border-b border-[var(--border)] flex items-center justify-between">
        <span className="font-semibold">모의투자 세션</span>
        <span className="num text-[var(--muted-foreground)]">{loaded ? `${entries.length}건` : '—'}</span>
      </div>
      <div className="flex-1 overflow-y-auto scroll-thin p-2 space-y-1.5">
        {entries.length === 0 ? (
          <QueryState
            status={status === 'ready' ? 'empty' : status}
            subject="세션 목록"
            onRetry={onRetry}
            skeletonRows={2}
            empty={{ title: '모의투자 세션 없음', description: '실행 중이거나 종료된 모의투자가 없습니다.' }}
          />
        ) : (
          entries.map((entry) => {
            const s = entry.session;
            return (
              <button
                key={s.session_id}
                type="button"
                data-selected={activeSessionId === s.session_id}
                onClick={() => onSelect(s.session_id)}
                className="session-card w-full text-left p-2.5 rounded border border-[var(--border)] bg-[var(--card)] hover:border-[var(--primary)] space-y-1"
              >
                <div className="flex items-center justify-between gap-1.5">
                  <span className="font-semibold text-[var(--foreground)] truncate">{entry.strategy_name}</span>
                  <StatusBadge tone={toBadgeTone(entry.state_tone)} mono={false}>
                    {s.state === 'RECOVERY_REQUIRED' ? '복구 필요' : entry.state_label_ko}
                  </StatusBadge>
                </div>
                <div className="text-caption text-[var(--meta)] truncate">
                  {s.markets.map((m) => m.market).join(', ')} · {entry.interval_label_ko}
                </div>
                <div className="text-caption text-[var(--meta)] num truncate">
                  {s.session_id.length > 22 ? `${s.session_id.slice(0, 22)}…` : s.session_id}
                </div>
              </button>
            );
          })
        )}
      </div>
      {loaded ? (
        <div className="shrink-0 h-10 px-2 border-t border-[var(--border)] flex items-center justify-between gap-2">
          <span className="text-caption text-[var(--meta)] num">
            진행 중 {activeCount} · 종료 {stoppedCount}
          </span>
          <OverflowMenu label={ROSTER_MENU_LABEL} items={menu} placement="up" />
        </div>
      ) : null}
    </aside>
  );
}
