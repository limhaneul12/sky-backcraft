import { useEffect, useRef, useState } from 'react';
import type { TradingControlStatus } from '@/lib/contracts';
import { formatClock, formatQty, makeRequestId } from '@/lib/decimal';
import { labelOfSessionState, labelOfTradingControlState } from '@/lib/liveops/labels';
import { liveHeldPositions } from '@/lib/liveops/positionManagement';
import {
  CONTROL_ACTION_KO,
  ControlNotSentError,
  STATE_AFTER,
  classifyControlFailure,
  permitSessions,
  readControlResponse,
  type ControlAction,
  type ControlApplied,
  type ControlRefusal,
} from '@/lib/liveops/tradingControl';
import { remedy, renderRemedy } from '@/lib/liveops/remedy';
import { ModalShell } from '@/components/ui/Primitives';
import type { TradingControlRead } from './TradingControlBlock';
import { RelativeTime } from '@/components/ui/RelativeTime';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

type Phase =
  | { kind: 'review' }
  | { kind: 'submitting' }
  /** The request left but its result is not known: the same request id is retried, never a new one. */
  | { kind: 'unknown'; message: string; code: string | null }
  | { kind: 'refused'; refusal: ControlRefusal }
  | { kind: 'done'; applied: ControlApplied };

export interface TradingControlReview {
  /** The read the operator was looking at when the dialog opened; its sequence is the one sent. */
  state: string;
  sequence: number;
  observedAtUtc: string;
  receivedAtMs: number;
}

export interface TradingControlDialogProps {
  action: ControlAction;
  reviewed: TradingControlReview;
  /** The order-sending switch as last read; `null` when it is not known. */
  sendSwitch: boolean | null;
  /** `live_order_control_available`; `null` when not read. */
  orderControlAvailable?: boolean | null;
  /** The session list as last read, with its read clock and the server's counts. */
  roster: TradingControlRead['roster'];
  globallyMasked: boolean;
  /** The current read of the same status, shown while an unknown outcome is being checked. */
  current: { state: string | null; sequence: number | null; receivedAtMs: number | null; usable: boolean };
  /**
   * Sends the request. `retry` is true only for the explicit retry of an unknown outcome, which
   * keeps the original request id and sequence. Throws on refusal or transport failure.
   */
  onSubmit: (request: {
    requestId: string;
    action: ControlAction;
    expectedSequence: number;
    retry: boolean;
    reviewed: { state: string; sequence: number };
  }) => Promise<TradingControlStatus>;
  onRefresh: () => void;
  onClose: () => void;
}

const RISK_UP: Record<ControlAction, boolean> = { start: true, resume: true, pause: false };

/**
 * The account-wide trading-control permit. Start and resume are T3-style: the consequence comes
 * first, focus starts on cancel, Enter on the dialog confirms nothing and the request is sent
 * once. Pause is T2 (reversible). Nothing is optimistic: the screen shows what the server's
 * response says, and a response without this request's receipt is "not confirmed".
 */
export function TradingControlDialog({
  action,
  reviewed,
  sendSwitch,
  orderControlAvailable,
  roster,
  globallyMasked,
  current,
  onSubmit,
  onRefresh,
  onClose,
}: TradingControlDialogProps) {
  // One request id per open. Only the explicit retry of an unknown outcome reuses it, so the
  // server's idempotency applies; a refusal is final for that id and a new open makes a new one.
  const [requestId] = useState(() => makeRequestId(`auto-control-${action}`));
  const [phase, setPhase] = useState<Phase>({ kind: 'review' });
  const sending = useRef(false);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const doneRef = useRef<HTMLButtonElement>(null);

  const label = CONTROL_ACTION_KO[action];
  const riskUp = RISK_UP[action];
  const split = permitSessions(roster.items, { total: roster.total, returned: roster.returned });
  const held = roster.items ? liveHeldPositions(roster.items) : null;
  const canConfirm = phase.kind === 'review' || phase.kind === 'unknown';
  // While the outcome is unknown the dialog cannot be dismissed by Escape, the backdrop or the
  // close icon: the request id would be lost with it. The explicit "닫기 (결과 미확인)" button is
  // the only way out, and it says what is given up.
  const dismissable = phase.kind !== 'submitting' && phase.kind !== 'unknown';

  useEffect(() => {
    if (phase.kind === 'done' || phase.kind === 'refused') doneRef.current?.focus();
  }, [phase.kind]);

  const submit = async () => {
    if (!canConfirm || sending.current) return;
    sending.current = true;
    const retry = phase.kind === 'unknown';
    setPhase({ kind: 'submitting' });
    try {
      const response = await onSubmit({
        requestId,
        action,
        expectedSequence: reviewed.sequence,
        retry,
        reviewed: { state: reviewed.state, sequence: reviewed.sequence },
      });
      const outcome = readControlResponse(action, requestId, response, orderControlAvailable ?? null);
      if (outcome.kind === 'applied') setPhase({ kind: 'done', applied: outcome.applied });
      else if (outcome.kind === 'refused') setPhase({ kind: 'refused', refusal: outcome.refusal });
      else setPhase({ kind: 'unknown', message: outcome.message, code: null });
    } catch (error) {
      if (error instanceof ControlNotSentError) {
        const step = remedy('refresh', `${error.message}. 서버에는 아무것도 보내지 않았습니다`);
        setPhase({
          kind: 'refused',
          refusal: { code: null, text: renderRemedy(step) ?? '', remedy: step, refreshable: true, certainty: 'not_sent' },
        });
      } else {
        const failure = classifyControlFailure(error);
        if (failure.kind === 'refused') setPhase({ kind: 'refused', refusal: failure.refusal });
        else setPhase({ kind: 'unknown', message: failure.message, code: failure.code });
      }
    } finally {
      sending.current = false;
    }
  };

  const confirmLabel = `거래 제어 ${label}`;
  const tone = riskUp
    ? 'bg-[var(--fault-solid)] text-white font-semibold hover:brightness-110'
    : 'border border-[var(--primary)] bg-[var(--card)] font-semibold hover:brightness-110';

  return (
    <ModalShell
      open
      title={`거래 제어 ${label}${riskUp ? ' · 주문 승인을 허용합니다' : ' · 주문 승인을 멈춥니다'}`}
      onClose={() => {
        if (dismissable) onClose();
      }}
      maxWidth="max-w-xl"
      initialFocusRef={cancelRef}
      busy={!dismissable}
    >
      <div data-testid="control-dialog" data-action={action} data-phase={phase.kind} className="space-y-3 text-body">
        {phase.kind === 'done' ? (
          <DonePanel action={action} applied={phase.applied} />
        ) : phase.kind === 'refused' ? (
          <RefusedPanel refusal={phase.refusal} requestId={requestId} />
        ) : (
          <>
            {riskUp ? (
              <Consequence split={split} roster={roster} held={null} sendSwitch={sendSwitch} masked={globallyMasked} />
            ) : (
              <p className="rounded border border-[var(--warn)] bg-[var(--warn-tint)] px-3 py-2 shadow-[inset_3px_0_0_0_var(--warn)]">
                <StatusGlyph
                  kind="warn"
                  label="일시정지하면 계좌 전체에서 새 주문과 청산·손절 주문이 승인되지 않습니다. 세션은 그대로 남고, 보유 포지션은 일시정지 동안 손절 관리가 되지 않습니다."
                  className="font-semibold text-[var(--foreground)] items-start [&>span:last-child]:whitespace-normal"
                />
              </p>
            )}
            {riskUp ? null : (
              <Consequence split={split} roster={roster} held={held} sendSwitch={sendSwitch} masked={globallyMasked} pause />
            )}

            <dl className="space-y-1">
              <div className="flex gap-x-3">
                <dt className="text-[var(--meta)] w-28 shrink-0">읽은 상태</dt>
                <dd data-testid="control-reviewed" className="num">
                  {labelOfTradingControlState(reviewed.state)} · 순번 {reviewed.sequence}
                  <span className="text-[var(--meta)]">
                    {' '}
                    · 서버 관측 {formatClock(reviewed.observedAtUtc)} KST
                  </span>
                </dd>
              </div>
              <div className="flex gap-x-3">
                <dt className="text-[var(--meta)] w-28 shrink-0">요청 기준</dt>
                <dd className="text-[var(--muted-foreground)]">
                  이 순번({reviewed.sequence})을 기준으로 보냅니다. 그 사이 서버 상태가 바뀌었으면 서버가 거절하고 아무것도 바꾸지 않습니다.
                </dd>
              </div>
            </dl>

            <ul className="pl-4 list-disc text-caption text-[var(--muted-foreground)] space-y-0.5">
              <li>세션을 만들거나 시작하지 않으며, 실주문 전송 스위치도 바꾸지 않습니다.</li>
              <li>긴급 정지를 해제하지 않습니다. 긴급 정지가 걸려 있으면 서버가 받아들이지 않습니다.</li>
              {riskUp ? (
                <li>
                  이후 실투자 세션을 시작하기 전에, 영수증과 현재 &quot;정상 가동&quot; 상태를 이 화면에서 다시 확인하십시오.
                </li>
              ) : (
                <li>다시 허용하려면 거래 제어 블록에서 재개해야 합니다. 재시작해도 일시정지는 그대로 남습니다.</li>
              )}
            </ul>

            {phase.kind === 'unknown' ? (
              <UnknownPanel
                message={phase.message}
                code={phase.code}
                requestId={requestId}
                current={current}
                onRefresh={onRefresh}
              />
            ) : null}
          </>
        )}

        <div className="flex items-center justify-end gap-2 pt-1">
          {phase.kind === 'done' ? (
            <button
              ref={doneRef}
              type="button"
              onClick={onClose}
              className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)]"
            >
              닫기
            </button>
          ) : phase.kind === 'refused' ? (
            <>
              {phase.refusal.refreshable ? (
                <button
                  type="button"
                  onClick={() => {
                    onRefresh();
                    onClose();
                  }}
                  className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)]"
                >
                  새로 불러오고 닫기
                </button>
              ) : null}
              <button
                ref={doneRef}
                type="button"
                onClick={onClose}
                className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)]"
              >
                닫기
              </button>
            </>
          ) : (
            <>
              <button
                ref={cancelRef}
                type="button"
                onClick={onClose}
                disabled={phase.kind === 'submitting'}
                className="h-8 px-3 rounded border border-[var(--border-control)] bg-[var(--card)] hover:border-[var(--primary)] disabled:opacity-40"
              >
                {phase.kind === 'unknown' ? '닫기 (결과 미확인)' : '취소'}
              </button>
              <button
                type="button"
                disabled={!canConfirm}
                onClick={() => void submit()}
                className={`h-8 px-3 rounded disabled:opacity-40 ${tone}`}
              >
                {phase.kind === 'submitting'
                  ? '처리 중…'
                  : phase.kind === 'unknown'
                    ? `같은 요청으로 다시 시도 · ${confirmLabel}`
                    : confirmLabel}
              </button>
            </>
          )}
        </div>
      </div>
    </ModalShell>
  );
}

function SessionLine({ row }: { row: { sessionId: string; market: string; state: string } }) {
  return (
    <li>
      <span className="num">{row.market}</span> · <span className="num select-all">{row.sessionId}</span> ·{' '}
      {labelOfSessionState(row.state)}
    </li>
  );
}

function Consequence({
  split,
  roster,
  held,
  sendSwitch,
  masked,
  pause = false,
}: {
  split: ReturnType<typeof permitSessions>;
  roster: TradingControlRead['roster'];
  held: ReturnType<typeof liveHeldPositions> | null;
  sendSwitch: boolean | null;
  masked: boolean;
  pause?: boolean;
}) {
  const switchText =
    sendSwitch === null
      ? '실주문 전송 스위치: 확인하지 못했습니다'
      : sendSwitch
        ? '실주문 전송 스위치: 켜짐'
        : '실주문 전송 스위치: 꺼짐';
  const running = split?.running ?? [];
  // What the list shows is stated as such. It can be old, incomplete or changed since, so
  // "none running" is never put as a fact about the server.
  const lead =
    split === null
      ? '세션 목록을 읽지 못해 영향을 알 수 없습니다. 실행 중인 LIVE 세션은 주문 승인이 허용되는 순간 주문을 낼 수 있게 됩니다.'
      : running.length > 0
        ? `읽은 목록에서 실행 중으로 보이는 LIVE 세션 ${running.length}개가, 주문 승인이 허용되는 순간 서버의 다른 조건이 맞으면 주문을 낼 수 있게 됩니다. 목록에 없는 실행 중 LIVE 세션도 같습니다.`
        : '읽은 목록에는 실행 중인 LIVE 세션이 보이지 않습니다. 목록은 불완전하거나 그 사이 바뀌었을 수 있으며, 실행 중인 모든 LIVE 세션은 주문 승인이 허용되는 순간 주문을 낼 수 있게 됩니다.';
  return (
    <div data-testid="control-consequence" className="space-y-1.5">
      {pause ? null : (
        <p className="rounded border border-[var(--error)] bg-[var(--err-tint)] px-3 py-2 shadow-[inset_3px_0_0_0_var(--error)]">
          <StatusGlyph
            kind="error"
            label={lead}
            className="font-semibold text-[var(--foreground)] items-start [&>span:last-child]:whitespace-normal"
          />
        </p>
      )}
      <ul className="pl-4 list-disc text-caption space-y-0.5">
        <li data-testid="control-send-switch">
          {switchText}
          {sendSwitch === false ? ' · 꺼져 있는 동안 주문은 나가지 않습니다' : ''}
          {sendSwitch === true && !pause ? ' · 승인이 허용되면 바로 주문이 나갈 수 있습니다' : ''}
        </li>
        <li data-testid="control-policy">서버 실주문 정책: 켜짐 (읽은 상태가 &quot;설정으로 비활성화&quot;가 아님)</li>
      </ul>
      {split === null ? null : (
        <div data-testid="control-sessions" className="space-y-0.5">
          <p className="font-semibold">
            LIVE 세션 · 읽은 목록 기준 ·{' '}
            <span className="font-normal num">
              <RelativeTime atMs={roster.receivedAtMs} fallback="읽은 시각 미확인" /> 읽음
            </span>
          </p>
          {split.truncated === true ? (
            <p role="status" data-testid="control-roster-truncated" className="text-caption text-[var(--warn)]">
              목록이 잘렸습니다 (서버의 전체 세션 {split.total}개 중 {split.returned}개만 읽음). 보이지 않는 LIVE 세션이 있을 수 있습니다.
            </p>
          ) : split.truncated === null ? (
            <p data-testid="control-roster-count-unknown" className="text-caption text-[var(--meta)]">
              서버가 전체 세션 수를 알려주지 않아 목록이 완전한지 알 수 없습니다.
            </p>
          ) : null}
          {split.running.length + split.others.length === 0 ? (
            <p className="text-caption text-[var(--meta)]">읽은 목록에 LIVE 세션이 없습니다</p>
          ) : (
            <ul className="pl-4 list-disc text-caption">
              {split.running.map((row) => (
                <SessionLine key={row.sessionId} row={row} />
              ))}
              {split.others.map((row) => (
                <SessionLine key={row.sessionId} row={row} />
              ))}
            </ul>
          )}
          {pause && held && held.length > 0 ? (
            <div data-testid="control-held" className="pt-0.5">
              <p className="text-caption font-semibold">손절 관리가 멈추는 보유 포지션 · 읽은 목록 기준</p>
              <ul className="pl-4 list-disc text-caption">
                {held.map((row) => (
                  <li key={row.key}>
                    <span className="num">{row.market}</span> ·{' '}
                    {row.holding === 'held'
                      ? `보유 ${formatQty(row.quantity, { masked, maxDecimals: 8 })}`
                      : '보유 여부를 확인하지 못함'}
                  </li>
                ))}
              </ul>
            </div>
          ) : null}
          {split.running.length > 0 && !pause ? (
            <p className="text-caption text-[var(--meta)]">
              실행 중이 아닌 세션은 허용되어도 주문을 내지 않습니다 (재개는 세션별로 따로 해야 합니다).
            </p>
          ) : null}
        </div>
      )}
    </div>
  );
}

function UnknownPanel({
  message,
  code,
  requestId,
  current,
  onRefresh,
}: {
  message: string;
  code: string | null;
  requestId: string;
  current: TradingControlDialogProps['current'];
  onRefresh: () => void;
}) {
  return (
    <div role="alert" data-testid="control-unknown" className="rounded border border-[var(--warn)] bg-[var(--warn-tint)] px-3 py-2 space-y-1">
      <StatusGlyph kind="warn" label={`결과를 확인하지 못했습니다 · ${message}`} className="font-semibold items-start [&>span:last-child]:whitespace-normal" />
      {code ? <code className="num text-caption text-[var(--meta)] select-all block">{code}</code> : null}
      <p className="text-caption">
        요청은 자동으로 다시 보내지지 않습니다. 같은 요청 번호로 다시 시도하면 서버가 중복을 걸러내고 처음 요청의 결과를 돌려줍니다.{' '}
        <code className="num select-all text-[var(--meta)]">{requestId}</code>
      </p>
      <div className="flex flex-wrap items-center gap-x-3 gap-y-1 text-caption">
        <button
          type="button"
          onClick={onRefresh}
          className="h-6 px-2 rounded border border-[var(--border-strong)] hover:border-[var(--primary)]"
        >
          지금 상태 새로 읽기
        </button>
        <span data-testid="control-current" className="num">
          {current.state === null || current.sequence === null
            ? '지금 상태를 읽지 못했습니다'
            : `지금 읽은 상태 ${labelOfTradingControlState(current.state)} · 순번 ${current.sequence}`}
          {current.state !== null && current.sequence !== null ? (
            <>
              {' · '}
              <RelativeTime atMs={current.receivedAtMs} />
              {current.usable ? '' : ' · 오래되었거나 마지막 읽기가 실패했습니다'}
            </>
          ) : null}
        </span>
      </div>
      <p className="text-caption text-[var(--meta)]">
        새로 읽어도 위 결과 미확인 표시는 지워지지 않습니다. 읽은 상태로 반영 여부를 짐작할 수는 있어도 이 요청의 결과로 확정되지는 않습니다.
        Esc·바깥 클릭으로는 닫히지 않습니다. &quot;닫기 (결과 미확인)&quot;로 닫으면 이 요청 번호를 잃어 같은 요청으로 다시 확인할 수 없으니, 그 전에 거래 제어 블록에서 현재 상태를 확인하십시오.
      </p>
    </div>
  );
}

function DonePanel({ action, applied }: { action: ControlAction; applied: ControlApplied }) {
  const expected = STATE_AFTER[action];
  const now = applied.snapshot;
  // The response carries this request's receipt and the CURRENT snapshot. On a replay the two can
  // differ (another request moved the state after this one), so they are shown as two facts and
  // the headline is the current state.
  const settled = applied.current && now.state === expected;
  return (
    <div data-testid="control-done" data-settled={settled} className="space-y-1.5">
      {settled ? (
        <p className="rounded border border-[var(--ok)] bg-[var(--ok-tint)] px-3 py-2 shadow-[inset_3px_0_0_0_var(--ok)]">
          <StatusGlyph
            kind="ok"
            label={`서버가 받아들였습니다 · 거래 제어 ${labelOfTradingControlState(now.state)} · 순번 ${now.sequence}`}
            className="font-semibold"
          />
        </p>
      ) : (
        <p className="rounded border border-[var(--warn)] bg-[var(--warn-tint)] px-3 py-2 shadow-[inset_3px_0_0_0_var(--warn)]">
          <StatusGlyph
            kind="warn"
            label={`지금 거래 제어는 ${labelOfTradingControlState(now.state)} · 순번 ${now.sequence}입니다`}
            className="font-semibold"
          />
        </p>
      )}
      {settled ? null : (
        <p role="status" data-testid="control-done-differs" className="text-[var(--warn)]">
          {applied.current
            ? `이 요청은 받아들여졌지만, 응답의 현재 상태는 이 조작이 만든 상태(${labelOfTradingControlState(expected)})가 아닙니다.`
            : `이 요청은 받아들여졌지만 그 뒤 상태가 바뀌었습니다 (이 요청의 순번 ${applied.receipt.sequence}, 지금 순번 ${now.sequence}).`}
        </p>
      )}
      <dl className="space-y-0.5 text-caption">
        <div className="flex gap-x-3">
          <dt className="text-[var(--meta)] w-28 shrink-0">이 요청의 영수증</dt>
          <dd className="num" data-testid="control-receipt">
            {CONTROL_ACTION_KO[action]} · 받아들임 · 이 요청의 순번 {applied.receipt.sequence} · {formatClock(applied.receipt.observedAtUtc)} KST
          </dd>
        </div>
        <div className="flex gap-x-3">
          <dt className="text-[var(--meta)] w-28 shrink-0">지금 상태</dt>
          <dd className="num" data-testid="control-snapshot">
            {labelOfTradingControlState(now.state)} · 순번 {now.sequence} · 서버 관측 {formatClock(now.observedAtUtc)} KST
          </dd>
        </div>
        <div className="flex gap-x-3">
          <dt className="text-[var(--meta)] w-28 shrink-0">요청 번호</dt>
          <dd>
            <code className="num select-all">{applied.requestId}</code>
          </dd>
        </div>
      </dl>
      <p data-testid="control-done-note">{doneNote(action, settled, now.state)}</p>
    </div>
  );
}

/** What may be said after an answer: a claim about admission needs the current state to support it. */
function doneNote(action: ControlAction, settled: boolean, state: string): string {
  if (settled && action === 'pause') {
    return '일시정지했습니다. 세션은 그대로 남아 있고 주문은 나가지 않으며, 보유 포지션은 다시 재개하기 전까지 손절 관리가 되지 않습니다.';
  }
  if (settled) {
    return '주문 승인이 허용되었습니다. 실행 중이던 LIVE 세션은 다른 조건이 맞으면 주문을 낼 수 있습니다. 세션을 만들거나 시작한 것은 아니며 실주문 전송 스위치도 그대로입니다. 새 LIVE 세션을 시작하기 전에 현재 상태가 "정상 가동"인지 이 화면의 거래 제어 블록에서 확인하십시오.';
  }
  if (state === 'RUNNING') {
    return '지금 상태는 정상 가동이라 주문 승인은 허용된 상태입니다. 이 상태는 이 요청이 만든 것이 아닐 수 있습니다. 새 LIVE 세션을 시작하기 전에 거래 제어 블록에서 현재 상태를 다시 확인하십시오.';
  }
  if (state === 'PAUSED') {
    return '지금 상태는 일시정지라 주문이 나가지 않고, 보유 포지션은 손절 관리가 되지 않습니다. 거래 제어 블록에서 현재 상태를 확인하십시오.';
  }
  return '지금 상태에서는 주문 승인이 허용되었다고 말할 수 없습니다. 거래 제어 블록에서 현재 상태를 확인하십시오.';
}

function RefusedPanel({ refusal, requestId }: { refusal: ControlRefusal; requestId: string }) {
  const head =
    refusal.certainty === 'none_changed'
      ? '서버가 거절했습니다 · 거래 제어는 바뀌지 않았습니다'
      : refusal.certainty === 'not_sent'
        ? '서버에 보내지 않았습니다 · 아무것도 바뀌지 않았습니다'
        : '서버가 오류로 답했습니다 · 반영되었는지 확인되지 않았습니다';
  return (
    <div role="alert" data-testid="control-refused" data-certainty={refusal.certainty} className="rounded border border-[var(--error)] bg-[var(--err-tint)] px-3 py-2 space-y-1">
      <StatusGlyph kind="error" label={head} className="font-semibold" />
      <p>{refusal.text}</p>
      {refusal.code ? <code className="num text-caption text-[var(--meta)] select-all">{refusal.code}</code> : null}
      <p className="text-caption text-[var(--meta)]">
        요청 번호 <code className="num select-all">{requestId}</code>
      </p>
    </div>
  );
}
