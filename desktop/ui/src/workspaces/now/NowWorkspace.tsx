import { useRef, type RefObject } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { OfflineGuardBanner } from '@/components/ui/Primitives';
import { intervalLabel } from '@/lib/liveops/labels';
import { useControlSnapshot } from '@/components/GlobalAuthorityBanner';
import { useNow } from '@/components/ui/RelativeTime';
import { formatClock } from '@/lib/decimal';
import type { PortfolioOverview } from '@/lib/contracts';
import type { AckLiveView } from '@/lib/liveops/accountFlowAck';
import { controlAvailability, type ControlAction } from '@/lib/liveops/tradingControl';
import { liveOpsBundleQuery, sessionListQuery } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import { PortfolioBooks } from '@/workspaces/home/PortfolioBooks';
import { LiveOperatorModals } from '@/workspaces/liveops/LiveOperatorModals';
import { TradingControlBlock, useTradingControlRead } from '@/workspaces/liveops/TradingControlBlock';
import type { ControlTarget } from '@/workspaces/liveops/liveWorkspaceHelpers';
import { useState } from 'react';
import { deriveMode, deriveOwnerItems, isActiveSession, ownerListEmptyCopy, type ModeTier, type ModeTone } from './mode';
import { NowHero } from './NowHero';

const TONE_CLASS: Record<ModeTone, { box: string; dot: string }> = {
  // Calm states sit on the ground; only a state that needs the owner gets a tinted band.
  ok: { box: '', dot: 'text-[var(--ok)]' },
  idle: { box: '', dot: 'text-[var(--muted-foreground)]' },
  warn: { box: 'bg-[var(--warn-tint)]', dot: 'text-[var(--warn)]' },
  fault: { box: 'bg-[var(--err-tint)]', dot: 'text-[var(--error-text)]' },
  unknown: { box: 'bg-[var(--unknown-tint)]', dot: 'text-[var(--unknown)]' },
};

/** The state's shape, drawn rather than typed so it does not change with the platform font. One per tier. */
function ModeMark({ tier, tone }: { tier: ModeTier; tone: ModeTone }) {
  const shape = {
    estop: <path d="M6.5 2h7L18 6.5v7L13.5 18h-7L2 13.5v-7Z" fill="currentColor" />,
    owner: <path d="M10 3 18 17H2Z" fill="currentColor" />,
    feed: (
      <>
        <circle cx="10" cy="10" r="6.25" fill="none" stroke="currentColor" strokeWidth="1.5" />
        <path d="M5.5 14.5 14.5 5.5" stroke="currentColor" strokeWidth="1.5" />
      </>
    ),
    unknown: <path d="M10 2.5 17.5 10 10 17.5 2.5 10Z" fill="none" stroke="currentColor" strokeWidth="1.5" />,
    attention: <rect x="3" y="3" width="14" height="14" fill="currentColor" />,
    running: <circle cx="10" cy="10" r="7" fill="currentColor" />,
    idle: <circle cx="10" cy="10" r="6.25" fill="none" stroke="currentColor" strokeWidth="1.5" />,
  }[tier];
  return (
    <svg aria-hidden="true" width="20" height="20" viewBox="0 0 20 20" className={`shrink-0 ${TONE_CLASS[tone].dot}`}>
      {shape}
    </svg>
  );
}

/**
 * 지금: is it safe, is anything waiting on the owner, what is running. Everything here is read
 * from the server's own answers; the only derivation is which sentence to say first.
 */
export function NowWorkspace() {
  const {
    client,
    authExpired,
    balanceMasked,
    pushToast,
    setWorkspace,
    setFocusedSessionId,
    setEstopModalOpen,
    setLiveSendModalOpen,
  } = useWorkbench();
  const queryClient = useQueryClient();
  const nowMs = useNow();
  const control = useControlSnapshot(nowMs);
  const controlRead = useTradingControlRead(nowMs);
  const controlLiveRef = useRef(controlRead);
  controlLiveRef.current = controlRead;
  const [controlTarget, setControlTarget] = useState<ControlTarget | null>(null);
  // Acknowledging external flows lives in 계좌; the shared modal host still wants these props.
  const ackLiveRef = useRef<AckLiveView | null>(null) as RefObject<AckLiveView>;

  const sessionsQuery = useQuery(sessionListQuery(client));
  const rawItems = sessionsQuery.data?.items;
  const liveSessions = Array.isArray(rawItems) ? rawItems.filter((s) => s.mode === 'LIVE') : null;
  const active = (liveSessions ?? []).filter(isActiveSession);
  const watched = active.find((s) => s.state === 'RUNNING') ?? active[0] ?? null;
  // With nothing running, the newest session still carries the roster (strategy names) the table needs.
  const newest = [...(liveSessions ?? [])].sort((a, b) => b.created_at_utc.localeCompare(a.created_at_utc))[0] ?? null;
  const bundleSession = watched ?? newest;
  const bundle = useQuery(
    liveOpsBundleQuery(client, { selectedSessionId: bundleSession?.session_id ?? null }, { enabled: bundleSession !== null }),
  );
  // The newest session carries the status too: a stopped session that still holds a coin is the server's to flag.
  const status = bundleSession ? (bundle.data?.live_status ?? null) : null;
  const risk = watched && bundle.data?.active_session?.session_id === watched.session_id ? bundle.data.active_session.account_risk : null;
  // The stale sources, oldest first; one never received sorts as the oldest.
  const stale = ([['잔고', risk?.balance], ['시세', risk?.feed]] as const)
    .flatMap(([source, read]) => {
      if (read?.freshness !== 'STALE' && read?.freshness !== 'UNAVAILABLE') return [];
      const ms = Date.parse(read.received_at_utc ?? '');
      return [{ source, receivedMs: Number.isNaN(ms) ? null : ms }];
    })
    .sort((a, b) => (a.receivedMs ?? 0) - (b.receivedMs ?? 0))[0];

  if (!client) return <OfflineGuardBanner workspaceTitle="홈" />;

  const strategyNames = new Map((bundle.data?.roster ?? []).map((row) => [row.session.session_id, row.strategy_name]));

  const tradingState = controlRead.status?.state ?? null;
  const items = deriveOwnerItems({
    emergencyLatched: control.emergencyLatched,
    liveSendEnabled: control.liveSendEnabled,
    tradingState,
    runningSessionCount: active.filter((s) => s.state === 'RUNNING').length,
    // Frozen: 내가 할 일 reads the watched session's step only, as before.
    nextAction: watched ? (status?.next_action ?? null) : null,
  });
  // Read-only peek at the overview the money view fetches (same key, no second request).
  const paperRunning =
    queryClient.getQueryData<PortfolioOverview>(['portfolio-overview', client.getBaseUrl()])?.paper.sessions_running ?? 0;
  const mode = deriveMode({
    authExpired,
    emergencyLatched: control.emergencyLatched,
    tradingState,
    controlHealth: controlRead.view.health,
    controlAgeMs: controlRead.view.ageMs,
    liveSessions,
    rosterFailed: sessionsQuery.isError,
    status,
    statusFailed: bundleSession !== null && bundle.isError,
    accountFeedStale: stale !== undefined,
    accountAgeMs: stale?.receivedMs == null ? null : nowMs - stale.receivedMs,
    staleSource: stale?.source,
    ownerItems: items,
    paperRunning,
  });
  const tone = TONE_CLASS[mode.tone];

  const openControlDialog = (action: ControlAction) => {
    const { status: st, receivedAtMs, view } = controlRead;
    if (!st || receivedAtMs === null || !controlAvailability(view)[action].available) return;
    setControlTarget({
      action,
      reviewed: { state: st.state, sequence: st.sequence, observedAtUtc: st.observed_at_utc, receivedAtMs },
    });
  };
  const run = (item: (typeof items)[number]) => {
    if (item.action === 'CLEAR_ESTOP') setEstopModalOpen(true);
    else if (item.action === 'OPEN_SEND_SWITCH') setLiveSendModalOpen(true);
    else if (item.action === 'OPEN_SESSION' && item.sessionId) {
      setFocusedSessionId(item.sessionId);
      setWorkspace('activity');
    }
  };

  return (
    <section aria-label="홈" className="flex-1 min-h-0 flex flex-col overflow-hidden bg-[var(--content)] text-body">
      <div className="flex-1 min-h-0 overflow-y-auto scroll-thin">
        <div
          role="status"
          data-testid="now-mode"
          data-tone={mode.tone}
          data-state={mode.tier}
          className={`border-b border-[var(--border)] px-6 py-4 flex items-center gap-4 ${tone.box}`}
        >
          <ModeMark tier={mode.tier} tone={mode.tone} />
          <div className="min-w-0">
            <h1 className="text-display font-semibold tracking-[-0.02em]">{mode.title}</h1>
            <p className="text-body text-[var(--muted-foreground)]">{mode.detail}</p>
          </div>
          <div className="ml-auto flex items-center gap-4 shrink-0">
            {items.length > 0 ? (
              <a href="#owner-items" className="text-body font-semibold underline underline-offset-4">
                내가 할 일 {items.length}건
              </a>
            ) : null}
            <span className="text-body text-[var(--muted-foreground)] num">
              {formatClock(new Date(nowMs).toISOString(), { zone: true })}
            </span>
          </div>
        </div>

        <NowHero
          live={{
            sessions: liveSessions,
            rosterFailure: sessionsQuery.isError ? { error: sessionsQuery.error, retry: () => void sessionsQuery.refetch() } : null,
            strategyNames,
            fills: watched ? (bundle.data?.fills ?? []) : [],
            fillsOf: watched ? `${watched.market} ${intervalLabel(watched.decision_interval)}` : null,
          }}
        />

        <div className="p-6 space-y-4">

        <section id="owner-items" aria-label="내가 할 일" className="rounded-md border border-[var(--border)] bg-[var(--card)]">
          <div className="px-3.5 py-2 border-b border-[var(--border)] flex items-center gap-2">
            <h2 className="text-section font-semibold">내가 할 일</h2>
            <span className="text-caption text-[var(--muted-foreground)]">
              {items.length === 0 ? ownerListEmptyCopy(mode.tier).caption : `${items.length}건`}
            </span>
          </div>
          {items.length === 0 ? (
            <p className="px-3.5 py-3 text-[var(--muted-foreground)]">
              {ownerListEmptyCopy(mode.tier).text}
            </p>
          ) : (
            <ul>
              {items.map((item) => (
                <li
                  key={item.id}
                  data-testid={`owner-item-${item.id}`}
                  className="px-3.5 py-3 border-b last:border-b-0 border-[var(--border)] flex items-center gap-3"
                >
                  <span className="text-caption rounded border border-[var(--warn)] text-[var(--warn)] px-1.5">소유자</span>
                  <div className="min-w-0 flex-1">
                    <div className="font-medium">{item.title}</div>
                    <p className="text-caption text-[var(--muted-foreground)]">{item.detail}</p>
                  </div>
                  {item.actionLabel ? (
                    <button
                      type="button"
                      onClick={() => run(item)}
                      className="h-8 px-3 rounded border border-[var(--primary)] bg-[var(--primary)] text-[var(--primary-foreground)] text-caption font-semibold shrink-0"
                    >
                      {item.actionLabel}
                    </button>
                  ) : null}
                </li>
              ))}
            </ul>
          )}
        </section>

        <section aria-label="실거래 승인" className="rounded-md border border-[var(--border)] bg-[var(--card)] overflow-hidden">
          <div className="px-3.5 py-2 border-b border-[var(--border)] flex items-center gap-2">
            <h2 className="text-section font-semibold">실거래 승인</h2>
            <span className="text-caption text-[var(--muted-foreground)]">사람만 여는 두 개의 문입니다</span>
            <button
              type="button"
              onClick={() => setLiveSendModalOpen(true)}
              className="ml-auto h-7 px-2.5 rounded border border-[var(--border-control)] hover:border-[var(--primary)] text-caption font-semibold"
            >
              실주문 전송 스위치
            </button>
          </div>
          <TradingControlBlock read={controlRead} onOpen={openControlDialog} />
        </section>

        <details>
          <summary className="cursor-pointer text-section font-semibold py-1">장부 자세히</summary>
          <div className="mt-3">
            <PortfolioBooks />
          </div>
        </details>

        </div>
      </div>

      <LiveOperatorModals
        client={client}
        queryClient={queryClient}
        balanceMasked={balanceMasked}
        controlRead={controlRead}
        controlLiveRef={controlLiveRef}
        controlTarget={controlTarget}
        onCloseControl={() => setControlTarget(null)}
        ackLiveRef={ackLiveRef}
        ackTarget={null}
        sessionsOnAccount={[]}
        onCloseAck={() => undefined}
        onRefreshBundle={() => bundle.refetch()}
        pushToast={pushToast}
      />
    </section>
  );
}
