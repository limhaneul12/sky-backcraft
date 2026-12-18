import { useRef, type RefObject } from 'react';
import { useQuery, useQueryClient } from '@tanstack/react-query';
import { OfflineGuardBanner } from '@/components/ui/Primitives';
import { useControlSnapshot } from '@/components/GlobalAuthorityBanner';
import { useNow } from '@/components/ui/RelativeTime';
import { formatClock } from '@/lib/decimal';
import type { AckLiveView } from '@/lib/liveops/accountFlowAck';
import { controlAvailability, type ControlAction } from '@/lib/liveops/tradingControl';
import { liveOpsBundleQuery, sessionListQuery } from '@/lib/liveops/queries';
import { useWorkbench } from '@/state/workbench';
import { PortfolioBooks } from '@/workspaces/home/PortfolioBooks';
import { LiveOperatorModals } from '@/workspaces/liveops/LiveOperatorModals';
import { TradingControlBlock, useTradingControlRead } from '@/workspaces/liveops/TradingControlBlock';
import type { ControlTarget } from '@/workspaces/liveops/liveWorkspaceHelpers';
import { useState } from 'react';
import { deriveMode, deriveOwnerItems, isActiveSession, type ModeTone } from './mode';
import { SessionTable } from './SessionTable';

const TONE_CLASS: Record<ModeTone, { box: string; dot: string; glyph: string }> = {
  ok: { box: 'border-[var(--ok)]/60 bg-[var(--ok-tint)]', dot: 'text-[var(--ok)]', glyph: '●' },
  idle: { box: 'border-[var(--border-strong)] bg-[var(--card)]', dot: 'text-[var(--muted-foreground)]', glyph: '○' },
  warn: { box: 'border-[var(--warn)]/70 bg-[var(--warn-tint)]', dot: 'text-[var(--warn)]', glyph: '▲' },
  fault: { box: 'border-[var(--error)]/80 bg-[var(--err-tint)]', dot: 'text-[var(--error-text)]', glyph: '■' },
  unknown: { box: 'border-[var(--unknown)]/60 bg-[var(--unknown-tint)]', dot: 'text-[var(--unknown)]', glyph: '◇' },
};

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
  const bundle = useQuery(
    liveOpsBundleQuery(client, { selectedSessionId: watched?.session_id ?? null }, { enabled: watched !== null }),
  );
  const status = watched ? (bundle.data?.live_status ?? null) : null;

  if (!client) return <OfflineGuardBanner workspaceTitle="지금" />;

  const tradingState = controlRead.status?.state ?? null;
  const mode = deriveMode({
    connected: true,
    authExpired,
    emergencyLatched: control.emergencyLatched,
    tradingState,
    liveSessions,
    causeKo: status ? `${status.headline_ko} · ${status.cause_ko}` : null,
  });
  const items = deriveOwnerItems({
    emergencyLatched: control.emergencyLatched,
    liveSendEnabled: control.liveSendEnabled,
    tradingState,
    runningSessionCount: active.filter((s) => s.state === 'RUNNING').length,
    nextAction: status?.next_action ?? null,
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
    <section aria-label="지금" className="flex-1 min-h-0 flex flex-col overflow-hidden bg-[var(--content)] text-body">
      <div className="flex-1 min-h-0 overflow-y-auto scroll-thin p-4 space-y-3">
        <div
          role="status"
          data-testid="now-mode"
          data-tone={mode.tone}
          className={`rounded-md border px-4 py-3 flex items-center gap-3 ${tone.box}`}
        >
          <span aria-hidden="true" className={`text-title ${tone.dot}`}>
            {tone.glyph}
          </span>
          <div className="min-w-0">
            <h1 className="text-title font-semibold">{mode.title}</h1>
            <p className="text-caption text-[var(--muted-foreground)]">{mode.detail}</p>
          </div>
          <span className="ml-auto text-caption text-[var(--muted-foreground)] num">
            {formatClock(new Date(nowMs).toISOString(), { zone: true })}
          </span>
        </div>

        <section aria-label="내가 할 일" className="rounded-md border border-[var(--border)] bg-[var(--card)]">
          <div className="px-3.5 py-2 border-b border-[var(--border)] flex items-center gap-2">
            <h2 className="text-section font-semibold">내가 할 일</h2>
            <span className="text-caption text-[var(--muted-foreground)]">
              {items.length === 0 ? '없음' : `${items.length}건`}
            </span>
          </div>
          {items.length === 0 ? (
            <p className="px-3.5 py-3 text-[var(--muted-foreground)]">
              지금 소유자가 할 일은 없습니다. 판단과 주문은 AI가 하고, 막히는 순간에만 여기에 항목이 올라옵니다.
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

        <PortfolioBooks />

        <SessionTable
          sessions={liveSessions}
          headline={status ? { sessionId: watched?.session_id ?? '', text: status.headline_ko } : null}
          onOpen={(sessionId) => {
            setFocusedSessionId(sessionId);
            setWorkspace('activity');
          }}
        />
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
