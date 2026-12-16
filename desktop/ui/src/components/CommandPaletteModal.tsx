import { useEffect, useMemo, useRef, useState } from 'react';
import { useQuery } from '@tanstack/react-query';
import { Search } from 'lucide-react';
import { WORKSPACE_META, useWorkbench, type WorkspaceId } from '@/state/workbench';
import { StatusBadge } from './ui/Primitives';

interface PaletteAction {
  id: string;
  group: string;
  label: string;
  hint: string;
  run: () => void;
}

export function CommandPaletteModal() {
  const {
    commandPaletteOpen,
    setCommandPaletteOpen,
    setWorkspace,
    setFocusedSessionId,
    setFocusedPolicyId,
    setFocusedRunId,
    setInspectorOpen,
    setWsDrawerOpen,
    toggleBalanceMasked,
    toggleTheme,
    setLiveSendModalOpen,
    setEstopModalOpen,
    client,
  } = useWorkbench();

  const [query, setQuery] = useState('');
  const [selectedIdx, setSelectedIdx] = useState(0);
  const inputRef = useRef<HTMLInputElement>(null);

  const sessionsQuery = useQuery({
    queryKey: ['automation-sessions-summary', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.automationSessionList(0, 30, signal);
    },
    enabled: Boolean(client) && commandPaletteOpen,
    retry: false,
  });

  const policiesQuery = useQuery({
    queryKey: ['policies-list-palette', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.policyQueryList(30, null, signal);
    },
    enabled: Boolean(client) && commandPaletteOpen,
    retry: false,
  });

  const runsQuery = useQuery({
    queryKey: ['runs-list-palette', client?.getBaseUrl()],
    queryFn: ({ signal }) => {
      if (!client) throw new Error('Desktop client unavailable');
      return client.historyQueryRuns(20, signal);
    },
    enabled: Boolean(client) && commandPaletteOpen,
    retry: false,
  });

  useEffect(() => {
    if (commandPaletteOpen) {
      setQuery('');
      setSelectedIdx(0);
      setTimeout(() => inputRef.current?.focus(), 20);
    }
  }, [commandPaletteOpen]);

  const actions = useMemo<PaletteAction[]>(() => {
    const items: PaletteAction[] = [];

    (Object.keys(WORKSPACE_META) as WorkspaceId[]).forEach((wsId) => {
      items.push({
        id: `ws-${wsId}`,
        group: '워크스페이스',
        label: WORKSPACE_META[wsId].label,
        hint: WORKSPACE_META[wsId].authorityLabel,
        run: () => setWorkspace(wsId),
      });
    });

    items.push(
      {
        id: 'act-ws-drawer',
        group: '도구',
        label: 'WebSocket 실시간 헬스 모니터 열기/접기',
        hint: 'SSE Telemetry',
        run: () => setWsDrawerOpen((prev) => !prev),
      },
      {
        id: 'act-inspector',
        group: '도구',
        label: '상세 원문 보기 열기/닫기 (⌘I)',
        hint: 'Raw JSON & Details',
        run: () => setInspectorOpen((prev) => !prev),
      },
      {
        id: 'act-privacy',
        group: '보안',
        label: '잔고 · 금액 프라이버시 마스킹 전환',
        hint: 'Privacy Toggle',
        run: () => toggleBalanceMasked(),
      },
      {
        id: 'act-theme',
        group: '화면',
        label: '다크 / 라이트 테마 전환',
        hint: 'Theme',
        run: () => toggleTheme(),
      },
      {
        id: 'act-live-send',
        group: '제어',
        label: 'LIVE ORDER SENDING 스위치 모달 열기',
        hint: 'live_order_control',
        run: () => setLiveSendModalOpen(true),
      },
      {
        id: 'act-estop',
        group: '제어',
        label: '긴급 정지 (E-STOP) 모달 열기',
        hint: 'trading_control',
        run: () => setEstopModalOpen(true),
      },
    );

    for (const sess of (sessionsQuery.data?.items ?? []).filter((s) => s.mode === 'LIVE')) {
      items.push({
        id: `sess-${sess.session_id}`,
        group: '실투자 세션',
        label: `${sess.market} · ${sess.decision_interval} (${sess.session_id})`,
        hint: sess.state,
        run: () => {
          setFocusedSessionId(sess.session_id);
          setWorkspace('live');
        },
      });
    }

    for (const pol of policiesQuery.data?.items ?? []) {
      items.push({
        id: `pol-${pol.policy_id}`,
        group: '전략',
        label: `${pol.name} (${pol.policy_id})`,
        hint: `${pol.family} · ${pol.origin}`,
        run: () => {
          setFocusedPolicyId(pol.policy_id);
          setWorkspace('strategy');
        },
      });
    }

    for (const run of runsQuery.data?.items ?? []) {
      items.push({
        id: `run-${run.run_id}`,
        group: '백테스트',
        label: run.run_id,
        hint: `${run.status} · ${run.model_count} models`,
        run: () => {
          setFocusedRunId(run.run_id);
          setWorkspace('strategy');
        },
      });
    }

    return items;
  }, [
    policiesQuery.data,
    runsQuery.data,
    sessionsQuery.data,
    setEstopModalOpen,
    setFocusedPolicyId,
    setFocusedRunId,
    setFocusedSessionId,
    setInspectorOpen,
    setLiveSendModalOpen,
    setWorkspace,
    setWsDrawerOpen,
    toggleBalanceMasked,
    toggleTheme,
  ]);

  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    if (!q) return actions.slice(0, 18);
    return actions
      .filter(
        (item) =>
          item.label.toLowerCase().includes(q) ||
          item.group.toLowerCase().includes(q) ||
          item.hint.toLowerCase().includes(q),
      )
      .slice(0, 18);
  }, [actions, query]);

  if (!commandPaletteOpen) return null;

  const execute = (item: PaletteAction) => {
    item.run();
    setCommandPaletteOpen(false);
  };

  return (
    <div
      className="fixed inset-0 z-50 flex items-start justify-center pt-16 px-4 bg-black/50"
      role="dialog"
      aria-modal="true"
      aria-label="커맨드 팔레트"
      onClick={(e) => {
        if (e.target === e.currentTarget) setCommandPaletteOpen(false);
      }}
    >
      <div className="w-full max-w-lg bg-[var(--card)] border border-[var(--border-strong)] rounded-md shadow-xl overflow-hidden text-caption">
        <div className="px-3 py-2.5 border-b border-[var(--border)] flex items-center gap-2">
          <Search className="w-4 h-4 text-[var(--muted-foreground)] shrink-0" strokeWidth={1.6} />
          <input
            ref={inputRef}
            type="text"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setSelectedIdx(0);
            }}
            onKeyDown={(e) => {
              if (e.key === 'ArrowDown') {
                e.preventDefault();
                setSelectedIdx((prev) => Math.min(prev + 1, Math.max(0, filtered.length - 1)));
              } else if (e.key === 'ArrowUp') {
                e.preventDefault();
                setSelectedIdx((prev) => Math.max(prev - 1, 0));
              } else if (e.key === 'Enter' && filtered[selectedIdx]) {
                e.preventDefault();
                execute(filtered[selectedIdx]);
              }
            }}
            placeholder="워크스페이스, 실투자 세션, 전략, 백테스트, 제어 명령 검색..."
            className="flex-1 bg-transparent text-[var(--foreground)] placeholder-[var(--muted-foreground)] text-section focus:outline-none"
          />
          <kbd className="num px-1.5 py-0.5 rounded border border-[var(--border)] text-[var(--muted-foreground)]">
            ESC
          </kbd>
        </div>

        <div className="max-h-72 overflow-y-auto scroll-thin divide-y divide-[var(--border)]">
          {filtered.length === 0 ? (
            <div className="p-4 text-center text-[var(--muted-foreground)]">일치하는 항목이 없습니다.</div>
          ) : (
            filtered.map((item, idx) => (
              <button
                key={item.id}
                type="button"
                onClick={() => execute(item)}
                onMouseEnter={() => setSelectedIdx(idx)}
                className={`w-full px-3 py-2 flex items-center justify-between gap-3 text-left transition-colors ${
                  idx === selectedIdx
                    ? 'bg-[var(--primary)]/14 text-[var(--foreground)]'
                    : 'hover:bg-[var(--content)] text-[var(--foreground)]'
                }`}
              >
                <div className="flex items-center gap-2 min-w-0">
                  <StatusBadge tone="muted">{item.group}</StatusBadge>
                  <span className="truncate">{item.label}</span>
                </div>
                <span className="num text-caption text-[var(--muted-foreground)] shrink-0">
                  {item.hint}
                </span>
              </button>
            ))
          )}
        </div>
      </div>
    </div>
  );
}
