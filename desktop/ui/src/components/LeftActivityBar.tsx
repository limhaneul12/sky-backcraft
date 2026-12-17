import { useQuery } from '@tanstack/react-query';
import {
  BarChart3,
  LayoutDashboard,
  PanelLeftClose,
  PanelLeftOpen,
  Play,
  Radio,
  Settings2,
  ShieldCheck,
} from 'lucide-react';
import { formatBytes, ratioPercent } from '@/lib/decimal';
import { sessionListQuery } from '@/lib/liveops/queries';
import { useWorkbench, type WorkspaceId } from '@/state/workbench';

const NAV_ITEMS: Array<{
  id: WorkspaceId;
  label: string;
  icon: typeof BarChart3;
  dividerBefore?: boolean;
}> = [
  { id: 'home', label: '홈', icon: LayoutDashboard },
  { id: 'strategy', label: '전략 · 백테스트', icon: BarChart3 },
  { id: 'paper', label: '모의투자', icon: Play },
  { id: 'live', label: '실투자', icon: ShieldCheck },
  { id: 'system', label: '서버 · 시스템', icon: Settings2, dividerBefore: true },
  { id: 'websocket', label: '웹소켓', icon: Radio },
];

export function LeftActivityBar() {
  const { workspace, setWorkspace, client, railMode, toggleRail } = useWorkbench();
  const expanded = railMode === 'expanded';

  const automationQuery = useQuery(sessionListQuery(client));

  const paperQuery = useQuery({
    queryKey: ['paper-sessions-summary', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.paperSessionQuery({ action: 'list', after_session_id: null, limit: 50 }, signal);
    },
    enabled: Boolean(client),
    refetchInterval: 25_000,
    retry: false,
  });

  const storageQuery = useQuery({
    queryKey: ['storage-usage', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.storageMaintenanceUsage(signal);
    },
    enabled: Boolean(client),
    refetchInterval: 60_000,
    retry: false,
  });

  const sessions = (automationQuery.data?.items ?? []).filter((s) => s.mode === 'LIVE');
  const liveActiveCount = sessions.filter(
    (s) => s.state === 'RUNNING' || s.state === 'NEEDS_RECONCILIATION',
  ).length;
  const needsReconCount = sessions.filter((s) => s.state === 'NEEDS_RECONCILIATION').length;
  const paperItems =
    paperQuery.data && 'items' in paperQuery.data && Array.isArray(paperQuery.data.items)
      ? paperQuery.data.items
      : [];
  const paperActiveCount = paperItems.filter((s) => s.state === 'RUNNING').length;

  const sqliteEffective = storageQuery.data?.sqlite?.effective_db_bytes;
  const sqliteLimit = storageQuery.data?.sqlite?.limit_bytes ?? 8 * 1024 * 1024 * 1024;
  const storagePct = ratioPercent(sqliteEffective ?? null, sqliteLimit) ?? 0;

  return (
    <aside
      data-rail={railMode}
      className={`${expanded ? 'w-44 px-2' : 'w-14 px-1.5'} shrink-0 bg-[var(--sidebar)] border-r border-[var(--border)] flex flex-col justify-between py-2 overflow-y-auto scroll-thin select-none`}
    >
      <nav className="space-y-0.5" aria-label="워크스페이스 탐색">
        {NAV_ITEMS.map((item) => {
          const Icon = item.icon;
          const active = workspace === item.id;
          const badge =
            item.id === 'paper' && paperActiveCount > 0
              ? { text: String(paperActiveCount), title: `모의투자 실행 ${paperActiveCount}건` }
              : item.id === 'live' && needsReconCount > 0
                ? { text: `◆${needsReconCount}`, title: `실투자 대조 필요 ${needsReconCount}건` }
                : item.id === 'live' && liveActiveCount > 0
                  ? { text: String(liveActiveCount), title: `실투자 세션 활성 ${liveActiveCount}건` }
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
        {expanded ? (
          <div className="pt-3 border-t border-[var(--border)] px-1 space-y-1.5 text-caption text-[var(--muted-foreground)]">
            <div className="flex items-center justify-between">
              <span>실투자 (LIVE)</span>
              <span className="num">{client ? `${liveActiveCount} 활성` : '—'}</span>
            </div>
            <div className="flex items-center justify-between">
              <span>모의투자</span>
              <span className="num">{client ? `${paperActiveCount} 활성` : '—'}</span>
            </div>

            <button
              type="button"
              onClick={() => setWorkspace('system')}
              className="w-full text-left pt-1.5 border-t border-[var(--border)] hover:text-[var(--foreground)] transition-colors"
            >
              <div className="mb-1">
                <span>SQLite 쿼터</span>
                <span className="block num">
                  {sqliteEffective !== undefined
                    ? `${formatBytes(sqliteEffective)} / ${formatBytes(sqliteLimit)}`
                    : '—'}
                </span>
              </div>
              <div className="h-1.5 rounded-full bg-[var(--background)] overflow-hidden border border-[var(--border)]">
                <div
                  className={`h-full transition-all ${
                    storagePct >= 85
                      ? 'bg-[var(--error)]'
                      : storagePct >= 65
                        ? 'bg-[var(--warning)]'
                        : 'bg-[var(--primary)]'
                  }`}
                  style={{ width: `${storagePct}%` }}
                />
              </div>
            </button>
          </div>
        ) : null}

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
