import type { ReactNode } from 'react';
import { formatQty } from '@/lib/decimal';
import { labelOfSessionState } from '@/lib/liveops/labels';
import {
  classifySessionFailure,
  type SessionAction,
  type SessionCommandView,
} from '@/lib/liveops/sessionCommands';
import { useWorkbench } from '@/state/workbench';
import { OperatorCommandDialog } from './OperatorCommandDialog';
import { StatusGlyph } from './ui/StatusGlyph';

export type SessionDesk = 'LIVE' | 'PAPER';

/** The write both desks send; only the tool behind `send` differs. */
export interface SessionCommand {
  action: SessionAction;
  request_id: string;
  session_id: string;
  expected_sequence: number;
}

/** The part of the server's answer the dialog reads; only a stop carries `stop_report`. */
export interface SessionCommandResult {
  session: { state: string };
  stop_report?: {
    remaining_open_orders: readonly unknown[];
    unconfirmed_orders: readonly unknown[];
    remaining_strategy_position: string | null;
  };
}

/** What a LIVE stop left behind, or `null` when the answer names nothing. */
function stopLeftovers(report: SessionCommandResult['stop_report'], market: string, masked: boolean): string | null {
  if (!report) return null;
  const open = report.remaining_open_orders.length;
  const unconfirmed = report.unconfirmed_orders.length;
  const quantity = report.remaining_strategy_position;
  const parts = [
    open > 0 ? `미체결 주문 ${open}건` : null,
    unconfirmed > 0 ? `확인되지 않은 주문 ${unconfirmed}건` : null,
    quantity !== null && Number(quantity) > 0 ? `보유 수량 ${formatQty(quantity, { masked })} ${market.split('-')[1] ?? ''}`.trim() : null,
  ].filter((part) => part !== null);
  return parts.length > 0 ? parts.join(' · ') : null;
}

const ACTION_KO: Record<SessionAction, string> = { pause: '일시정지', resume: '재개', stop: '종료' };

const COPY: Record<SessionDesk, Record<SessionAction, { description: string; consequence: string }>> = {
  LIVE: {
    pause: {
      description: '이 세션의 전략 판단과 신규 주문을 멈춥니다. 보유 코인은 팔지 않고, 업비트의 미체결 주문도 취소하지 않습니다.',
      consequence: '일시정지 중에도 이 세션의 손절 주문은 나갈 수 있습니다.',
    },
    resume: {
      description: '일시정지된 세션의 전략 판단을 다시 시작합니다. 멈춘 동안 놓친 신호는 다시 실행하지 않습니다.',
      consequence: '재개하면 이 세션이 다시 신규 주문을 낼 수 있습니다.',
    },
    stop: {
      description: '이 세션을 끝냅니다. 보유 코인은 팔지 않고, 업비트의 미체결 주문도 취소하지 않습니다.',
      consequence: '종료한 세션은 재개할 수 없고, 종료한 뒤에는 이 세션의 손절도 작동하지 않습니다.',
    },
  },
  PAPER: {
    pause: {
      description: '모의 세션의 판단을 멈춥니다. 실주문과 실계좌에는 영향이 없습니다.',
      consequence: '대기 중인 모의 주문은 취소되며, 재개해도 되살아나지 않습니다.',
    },
    resume: {
      description: '서버가 멈춘 동안의 확정 봉을 확인한 뒤 모의 세션을 다시 시작합니다. 실주문과 실계좌에는 영향이 없습니다.',
      consequence: '빠진 봉을 채우지 못하면 세션은 복구 필요 상태가 됩니다.',
    },
    stop: {
      description: '모의 세션을 끝냅니다. 실주문과 실계좌에는 영향이 없고, 기록은 남습니다.',
      consequence: '종료한 모의투자 세션은 다시 시작할 수 없습니다.',
    },
  },
};

/** Pause or resume, whichever fits the state, and stop. An ended session has none. Opens the dialog; sends nothing. */
export function SessionControlButtons({
  view,
  blocked = null,
  resumeElsewhere = false,
  onOpen,
}: {
  view: SessionCommandView;
  /** A reason that holds for every action, such as an expired sign-in. */
  blocked?: string | null;
  /** The status band above already carries the resume button, so it is not repeated here. */
  resumeElsewhere?: boolean;
  onOpen: (action: SessionAction) => void;
}) {
  if (view.state === 'STOPPED') return null;
  const actions: SessionAction[] = view.state === 'RUNNING' ? ['pause', 'stop'] : resumeElsewhere ? ['stop'] : ['resume', 'stop'];
  const reasons = [...new Set(actions.map((action) => blocked ?? view.offers[action]).filter((reason) => reason !== null))];
  const reasonId = `session-controls-reason-${view.sessionId}`;
  return (
    <div role="group" aria-label="세션 제어" className="flex flex-wrap items-center gap-2">
      {actions.map((action) => {
        const disabled = (blocked ?? view.offers[action]) !== null;
        return (
          <button
            key={action}
            type="button"
            disabled={disabled}
            aria-describedby={disabled ? reasonId : undefined}
            onClick={() => onOpen(action)}
            className={`h-7 px-2.5 rounded border bg-[var(--card)] text-caption font-semibold whitespace-nowrap disabled:opacity-40 ${
              action === 'stop'
                ? 'border-[var(--error)] text-[var(--error-text)] enabled:hover:bg-[var(--err-tint)]'
                : 'border-[var(--border-control)] enabled:hover:border-[var(--primary)]'
            }`}
          >
            세션 {ACTION_KO[action]}…
          </button>
        );
      })}
      {reasons.length > 0 ? (
        <span id={reasonId} className="text-caption text-[var(--muted-foreground)]">
          {reasons.join(' · ')}
        </span>
      ) : null}
    </div>
  );
}

/**
 * The confirmation every session action goes through. At confirm the session is read again: the
 * request carries that read's sequence, and nothing is sent when the read fails or the server
 * would refuse the action from the state it shows.
 */
export function SessionControlDialog({
  desk,
  action,
  view,
  name,
  market,
  note,
  reread,
  send,
  onDone,
  onClose,
}: {
  desk: SessionDesk;
  action: SessionAction;
  /** The session as it was when the dialog opened. */
  view: SessionCommandView;
  name: string | null;
  market: string;
  /** What else is true of the session right now, such as unresolved orders. */
  note?: ReactNode;
  /** One fresh read of this session; `null` when it failed or no longer lists the session. */
  reread: () => Promise<SessionCommandView | null>;
  send: (command: SessionCommand) => Promise<SessionCommandResult>;
  onDone: (message: string, tone: 'ok') => void;
  onClose: () => void;
}) {
  const { balanceMasked } = useWorkbench();
  const verb = ACTION_KO[action];
  const copy = COPY[desk][action];
  const title = `${desk === 'LIVE' ? '실거래' : '모의투자'} 세션 ${verb}`;
  const applied = ({ session: { state } }: SessionCommandResult) =>
    `세션 ${verb} 요청이 반영되었습니다 · 현재 상태 ${state === 'RECOVERY_REQUIRED' ? '복구 필요' : labelOfSessionState(state)}`;
  const leftovers = (response: SessionCommandResult) =>
    desk === 'LIVE' && action === 'stop' ? stopLeftovers(response.stop_report, market, balanceMasked) : null;
  return (
    <OperatorCommandDialog
      title={title}
      description={copy.description}
      irreversible={copy.consequence}
      confirmLabel={`세션 ${verb}`}
      idPrefix={`${desk === 'LIVE' ? 'auto' : 'paper'}-${action}`}
      askReason={false}
      classify={classifySessionFailure}
      facts={
        <dl className="grid grid-cols-[auto_1fr] gap-x-3 gap-y-1">
          <dt className="text-[var(--meta)]">구분</dt>
          <dd className="font-semibold">{desk === 'LIVE' ? 'LIVE · 실계좌 · 실주문' : 'VIRTUAL / SIMULATED · 실주문 없음'}</dd>
          <dt className="text-[var(--meta)]">전략</dt>
          <dd className="min-w-0 break-words">{name ?? '전략 이름을 받지 못했습니다'}</dd>
          <dt className="text-[var(--meta)]">마켓</dt>
          <dd className="num">{market}</dd>
          <dt className="text-[var(--meta)]">세션</dt>
          <dd className="num min-w-0 break-all select-all">{view.sessionId}</dd>
          <dt className="text-[var(--meta)]">상태</dt>
          <dd>{view.state === 'RECOVERY_REQUIRED' ? '복구 필요' : labelOfSessionState(view.state)}</dd>
          {note ? <dd className="col-span-2 text-[var(--warn)]">{note}</dd> : null}
        </dl>
      }
      prepare={async () => {
        const fresh = await reread();
        if (!fresh || fresh.sessionId !== view.sessionId) {
          return { ok: false, text: '세션을 새로 읽지 못해 보내지 않았습니다. 다시 시도하십시오' };
        }
        const refusal = fresh.offers[action];
        if (refusal !== null) return { ok: false, text: `보내지 않았습니다. 새로 읽은 상태에서는 ${refusal}` };
        return { ok: true, body: { action, session_id: fresh.sessionId, expected_sequence: fresh.sequence } };
      }}
      send={({ reason: _reason, ...command }) => send(command)}
      onDone={(response) => {
        // Leftovers stay in the dialog until the operator closes it (`renderDone`).
        if (leftovers(response) !== null) return;
        onDone(applied(response), 'ok');
        onClose();
      }}
      renderDone={(response) => {
        const left = leftovers(response);
        return left === null ? null : (
          <p role="alert" data-testid="session-stop-leftovers" className="rounded border border-[var(--warn)] bg-[var(--warn-tint)] px-3 py-2">
            <StatusGlyph
              kind="warn"
              label={`${applied(response)} · ${left} — 이 세션의 손절은 더 이상 작동하지 않습니다`}
              className="font-semibold items-start [&>span:last-child]:whitespace-normal"
            />
          </p>
        );
      }}
      onClose={onClose}
    />
  );
}
