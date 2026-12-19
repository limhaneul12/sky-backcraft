import { useQuery } from '@tanstack/react-query';
import {
  Activity,
  ChartCandlestick,
  FlaskConical,
  Gauge,
  PanelLeftClose,
  PanelLeftOpen,
  Plug,
  Settings2,
  Wallet,
} from 'lucide-react';
import { sessionListQuery } from '@/lib/liveops/queries';
import { useWorkbench, type WorkspaceId } from '@/state/workbench';

/** One surface per question the supervisor asks. Owner actions live inside them, not in nav. */
const NAV_ITEMS: Array<{
  id: WorkspaceId;
  label: string;
  icon: typeof Gauge;
  dividerBefore?: boolean;
}> = [
  { id: 'now', label: '홈', icon: Gauge },
  { id: 'activity', label: '실거래', icon: Activity },
  { id: 'paper', label: '모의투자', icon: ChartCandlestick },
  { id: 'research', label: '연구', icon: FlaskConical },
  { id: 'account', label: '계좌', icon: Wallet },
  { id: 'connection', label: '연결', icon: Plug, dividerBefore: true },
  { id: 'settings', label: '설정', icon: Settings2 },
];

export function LeftActivityBar() {
  const { workspace, setWorkspace, client, railMode, toggleRail } = useWorkbench();
  const expanded = railMode === 'expanded';

  const automationQuery = useQuery(sessionListQuery(client));
  const needsReconCount = (automationQuery.data?.items ?? []).filter(
    (s) => s.mode === 'LIVE' && s.state === 'NEEDS_RECONCILIATION',
  ).length;

  return (
    <aside
      data-rail={railMode}
      className={`${expanded ? 'w-44 px-2' : 'w-14 px-1.5'} shrink-0 bg-[var(--sidebar)] border-r border-[var(--border)] flex flex-col justify-between py-2 overflow-y-auto scroll-thin select-none`}
    >
      <nav className="space-y-0.5" aria-label="화면 탐색">
        {NAV_ITEMS.map((item) => {
          const Icon = item.icon;
          const active = workspace === item.id;
          const badge =
            item.id === 'now' && needsReconCount > 0
              ? { text: `◆${needsReconCount}`, title: `실거래 대조 필요 ${needsReconCount}건` }
              : null;
          return (
            <div key={item.id}>
              {item.dividerBefore ? <div className="my-2 border-t border-[var(--border)]" /> : null}
              <button
                type="button"
                data-active={active}
                aria-current={active ? 'page' : undefined}
                aria-label={badge ? `${item.label} · ${badge.title}` : expanded ? undefined : item.label}
                title={badge ? `${item.label} · ${badge.title}` : item.label}
                onClick={() => setWorkspace(item.id)}
                className={`nav-btn relative w-full h-8 rounded text-caption flex items-center gap-2 text-[var(--muted-foreground)] hover:text-[var(--foreground)] transition-colors ${
                  expanded ? 'px-2' : 'justify-center'
                }`}
              >
                <Icon className="w-4 h-4 shrink-0" strokeWidth={1.5} />
                {expanded ? <span className="truncate">{item.label}</span> : null}
                {badge ? (
                  <span
                    aria-hidden="true"
                    className={`badge-muted rounded num text-caption leading-none ${
                      expanded ? 'ml-auto px-1 py-0.5' : 'absolute -top-0.5 right-0 px-0.5'
                    }`}
                  >
                    {badge.text}
                  </span>
                ) : null}
              </button>
            </div>
          );
        })}
      </nav>

      <div className="mt-3 space-y-2">
        <button
          type="button"
          onClick={toggleRail}
          aria-label={expanded ? '탐색 레일 접기' : '탐색 레일 펼치기'}
          title={`${expanded ? '탐색 레일 접기' : '탐색 레일 펼치기'} (⌘\\)`}
          className="w-full h-7 rounded flex items-center justify-center text-[var(--muted-foreground)] hover:text-[var(--foreground)]"
        >
          {expanded ? (
            <PanelLeftClose className="w-4 h-4" strokeWidth={1.5} />
          ) : (
            <PanelLeftOpen className="w-4 h-4" strokeWidth={1.5} />
          )}
        </button>
      </div>
    </aside>
  );
}
