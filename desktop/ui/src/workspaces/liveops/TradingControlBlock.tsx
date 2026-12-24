import { useQuery } from '@tanstack/react-query';
import type { AutomationSessionView, TradingControlStatus } from '@/lib/contracts';
import { formatClock } from '@/lib/decimal';
import { labelOfTradingControlState } from '@/lib/liveops/labels';
import { liveOrderControlStatusQuery, sessionListQuery, tradingControlStatusQuery } from '@/lib/liveops/queries';
import {
  CONTROL_ACTIONS,
  CONTROL_ACTION_KO,
  controlAvailability,
  controlReadHealth,
  type ActionAvailability,
  type ControlAction,
  type ControlReadHealth,
  type ControlReadView,
} from '@/lib/liveops/tradingControl';
import { useWorkbench } from '@/state/workbench';
import { RelativeTime, refreshedAgo } from '@/components/ui/RelativeTime';
import { StatusGlyph, type StatusGlyphKind } from '@/components/ui/StatusGlyph';

export interface TradingControlRead {
  view: ControlReadView;
  status: TradingControlStatus | null;
  receivedAtMs: number | null;
  refreshing: boolean;
  refetch: () => void;
  /** The order-sending switch as read; `null` when unknown or when that read is old or failed. */
  sendSwitch: boolean | null;
  /** The session list the review is built from, with its own read clock and the server's counts. */
  roster: {
    items: readonly AutomationSessionView[] | null;
    total: number | null;
    returned: number | null;
    receivedAtMs: number | null;
    health: ControlReadHealth;
  };
}

/**
 * The status read the operator looks at, from the shared query. The sequence a request carries is
 * the one from this read, never one fetched separately for the purpose.
 */
export function useTradingControlRead(nowMs: number): TradingControlRead {
  const { client, authExpired } = useWorkbench();
  const trading = useQuery(tradingControlStatusQuery(client));
  const send = useQuery(liveOrderControlStatusQuery(client));
  const list = useQuery(sessionListQuery(client));
  const listItems = Array.isArray(list.data?.items) ? list.data.items : null;
  const status = trading.data ?? null;
  const health = controlReadHealth({
    hasData: status !== null,
    isError: trading.isError,
    isLoading: trading.isLoading,
    dataUpdatedAtMs: trading.dataUpdatedAt,
    nowMs: Math.max(nowMs, trading.dataUpdatedAt),
  });
  const sendHealth = controlReadHealth({
    hasData: send.data !== undefined,
    isError: send.isError,
    isLoading: send.isLoading,
    dataUpdatedAtMs: send.dataUpdatedAt,
    nowMs: Math.max(nowMs, send.dataUpdatedAt),
  });
  // A list response that is not a list is a failed read, not an empty roster.
  const rosterHealth: ControlReadHealth =
    list.data !== undefined && listItems === null
      ? 'FAILED'
      : controlReadHealth({
          hasData: listItems !== null,
          isError: list.isError,
          isLoading: list.isLoading,
          dataUpdatedAtMs: list.dataUpdatedAt,
          nowMs: Math.max(nowMs, list.dataUpdatedAt),
        });
  return {
    view: {
      status,
      health,
      ageMs: trading.dataUpdatedAt > 0 ? nowMs - trading.dataUpdatedAt : null,
      authExpired,
      roster: rosterHealth,
      orderControlAvailable: send.data?.live_order_control_available ?? null,
    },
    roster: {
      items: listItems,
      total: typeof list.data?.total_count === 'number' ? list.data.total_count : null,
      returned: listItems ? listItems.length : null,
      receivedAtMs: list.dataUpdatedAt > 0 ? list.dataUpdatedAt : null,
      health: rosterHealth,
    },
    status,
    receivedAtMs: trading.dataUpdatedAt > 0 ? trading.dataUpdatedAt : null,
    refreshing: trading.isFetching,
    refetch: () => {
      void trading.refetch();
      void send.refetch();
      void list.refetch();
    },
    sendSwitch: send.data !== undefined && sendHealth === 'FRESH' ? send.data.live_trading_enabled : null,
  };
}

const STATE_GLYPH: Record<string, StatusGlyphKind> = {
  RUNNING: 'ok',
  STANDBY: 'off',
  PAUSED: 'warn',
  DISABLED_BY_CONFIG: 'off',
  EMERGENCY_STOP_ACTIVE: 'estop',
};

const ACTION_HINT: Record<ControlAction, string> = {
  start: '대기 → 정상 가동',
  resume: '일시정지 → 정상 가동',
  pause: '정상 가동 → 일시정지',
};

/**
 * "거래 제어": the account-wide admission permit. It shows what the last read says and, for each
 * action, whether it is offered and why not. It is the step the cause ladder points to when
 * admission is blocked or paused.
 */
export function TradingControlBlock({
  read,
  onOpen,
}: {
  read: TradingControlRead;
  onOpen: (action: ControlAction) => void;
}) {
  const { status, view } = read;
  const availability = controlAvailability(view);
  // When nothing is offered for one and the same reason (latch, policy off, an old or failed
  // read), the reason is said once instead of three times.
  const first = availability.start;
  const shared =
    !first.available &&
    CONTROL_ACTIONS.every((action) => {
      const offer = availability[action];
      return !offer.available && offer.code === first.code && offer.reason === first.reason;
    })
      ? first
      : null;
  const stateLabel = status ? labelOfTradingControlState(status.state) : '확인 불가';
  const glyph: StatusGlyphKind = status ? (STATE_GLYPH[status.state] ?? 'unknown') : 'unknown';
  const readNote =
    view.health === 'FAILED'
      ? '마지막 읽기 실패 · 아래 값은 마지막으로 읽은 값입니다'
      : view.health === 'STALE'
        ? `${refreshedAgo(view.ageMs ?? null)} · 새로 불러온 뒤에만 제어할 수 있습니다`
        : view.health === 'LOADING'
          ? '읽는 중'
          : null;
  return (
    <section
      aria-label="거래 제어"
      data-testid="trading-control-block"
      data-state={status?.state ?? 'unknown'}
      data-health={view.health}
      className="shrink-0 border-b border-[var(--border)] bg-[var(--card)] px-3 py-2 space-y-1.5"
    >
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1">
        <h3 className="text-section font-semibold">거래 제어</h3>
        <StatusGlyph kind={glyph} label={stateLabel} className="font-semibold" />
        <span data-testid="control-sequence" className="num text-caption text-[var(--muted-foreground)]">
          순번 {status ? status.sequence : '—'}
        </span>
        <span className="text-caption text-[var(--meta)] num">
          서버 관측 {status ? `${formatClock(status.observed_at_utc)} KST` : '—'} · 수신{' '}
          <RelativeTime atMs={read.receivedAtMs} />
        </span>
        {readNote ? (
          <StatusGlyph kind={view.health === 'LOADING' ? 'progress' : 'stale'} label={readNote} className="text-caption" />
        ) : null}
        <button
          type="button"
          disabled={read.refreshing}
          onClick={read.refetch}
          className="ml-auto h-6 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)] text-caption disabled:opacity-40"
        >
          {read.refreshing ? '불러오는 중' : '새로 읽기'}
        </button>
      </div>
      <p className="text-caption text-[var(--muted-foreground)]">
        계좌 전체의 주문 승인을 허용하거나 멈춥니다. 세션을 만들거나 시작하지 않고, 실주문 전송 스위치도 바꾸지 않으며, 긴급 정지는 해제하지 않습니다.
      </p>
      {status?.state === 'DISABLED_BY_CONFIG' ? (
        <p data-testid="control-stored-hidden" className="text-caption text-[var(--muted-foreground)]">
          서버 실주문 정책이 꺼져 있는 동안 서버는 저장된 거래 제어 상태를 &quot;설정으로 비활성화&quot;로 가려서 보여 줍니다. 저장된 상태(대기·정상 가동·일시정지)는 이 화면에서 알 수 없습니다.
        </p>
      ) : null}
      {shared ? (
        <div data-testid="control-uniform" className="space-y-1">
          <ul className="flex flex-wrap gap-2">
            {CONTROL_ACTIONS.map((action) => (
              <li key={action} data-testid={`control-row-${action}`} data-available="false">
                <button
                  type="button"
                  disabled
                  aria-describedby="control-reason-all"
                  className="h-7 w-24 px-2 rounded border border-[var(--border-control)] bg-[var(--card)] text-caption font-semibold opacity-40"
                >
                  {CONTROL_ACTION_KO[action]}
                </button>
              </li>
            ))}
          </ul>
          <p id="control-reason-all" data-testid="control-reason-all" data-code={shared.code} className="text-caption text-[var(--muted-foreground)]">
            {shared.reason}
          </p>
        </div>
      ) : (
        <ul className="space-y-1">
          {CONTROL_ACTIONS.map((action) => (
            <ActionRow key={action} action={action} offer={availability[action]} onOpen={onOpen} />
          ))}
        </ul>
      )}
    </section>
  );
}

function ActionRow({
  action,
  offer,
  onOpen,
}: {
  action: ControlAction;
  offer: ActionAvailability;
  onOpen: (action: ControlAction) => void;
}) {
  const reasonId = `control-reason-${action}`;
  return (
    <li data-testid={`control-row-${action}`} data-available={offer.available} className="flex flex-wrap items-center gap-x-3 gap-y-0.5">
      <button
        type="button"
        disabled={!offer.available}
        aria-describedby={offer.available ? undefined : reasonId}
        onClick={() => onOpen(action)}
        className="h-7 w-24 shrink-0 px-2 rounded border border-[var(--border-control)] bg-[var(--card)] text-caption font-semibold hover:border-[var(--primary)] disabled:opacity-40 disabled:hover:border-[var(--border-control)]"
      >
        {CONTROL_ACTION_KO[action]}
      </button>
      <span className="text-caption text-[var(--meta)] num w-44 shrink-0">{ACTION_HINT[action]}</span>
      {offer.available ? (
        <span className="text-caption text-[var(--muted-foreground)]">지금 읽은 상태에서 서버가 받아들이는 조작입니다 · 검토 후 확인</span>
      ) : (
        <span id={reasonId} data-testid={`control-reason-${action}`} data-code={offer.code} className="text-caption text-[var(--muted-foreground)]">
          {offer.reason}
        </span>
      )}
    </li>
  );
}
