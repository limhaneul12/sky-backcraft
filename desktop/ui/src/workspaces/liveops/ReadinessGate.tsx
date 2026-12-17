import { useState, type ReactNode } from 'react';
import type { AutomationExternalAccountFlowProjection } from '@/lib/contracts';
import { deriveCauseLadder, describeAccountFlowFacts, type Cause } from '@/lib/liveops/causes';
import type { GateCellModel, GateModel } from '@/lib/liveops/readiness';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

/** Money cells put the used amount on the value line so digits are never clipped by the limit. */
function cellLines(cell: GateCellModel): { value: string; detail: string } {
  const [used, limit] = cell.maskedSensitive ? cell.headline.split(' / ') : [cell.headline];
  return used !== undefined && limit
    ? { value: used, detail: `한도 ${limit} · ${cell.detail}` }
    : { value: cell.headline, detail: cell.detail };
}

/** "신규 진입 차단 · 사유 5건 — …" keeps only the verdict, so the root cause can take its place. */
function verdictOf(text: string): string {
  const cut = text.search(/ · 사유 \d+건/);
  return cut > 0 ? text.slice(0, cut) : text;
}

/** How many causes show without a click. */
const VISIBLE_CAUSES = 3;

/** The unexplained balance difference as three labelled facts. */
function AccountFlowFactList({
  flow,
  masked,
  hasAction,
}: {
  flow: AutomationExternalAccountFlowProjection | null | undefined;
  masked: boolean;
  /** The acknowledge entry states the blocked reasons in Korean itself. */
  hasAction: boolean;
}) {
  const facts = describeAccountFlowFacts(flow, masked);
  if (!facts) return null;
  return (
    <dl data-testid="account-flow-facts" className="flex flex-wrap gap-x-5 gap-y-0.5 text-caption">
      <div className="flex gap-1.5">
        <dt className="text-[var(--meta)]">차이 금액</dt>
        <dd className="num">{facts.delta}</dd>
      </div>
      <div className="flex gap-1.5">
        <dt className="text-[var(--meta)]">차이가 난 통화</dt>
        <dd className="num">{facts.currencies}</dd>
      </div>
      <div className="flex gap-1.5">
        <dt className="text-[var(--meta)]">인정 가능 여부</dt>
        <dd>{facts.acknowledgeable ? '인정 가능' : '인정 불가'}</dd>
      </div>
      {!hasAction && !facts.acknowledgeable && facts.blockedReasons.length > 0 ? (
        <div className="flex gap-1.5 basis-full">
          <dt className="text-[var(--meta)]">인정할 수 없는 이유</dt>
          <dd className="num select-all" title="원본 코드">
            {facts.blockedReasons.join(' · ')}
          </dd>
        </div>
      ) : null}
    </dl>
  );
}

function CauseCodes({ cause }: { cause: Cause }) {
  return (
    <code className="num text-caption text-[var(--meta)] select-all" title="원본 사유 코드">
      {cause.codes.join(' · ')}
    </code>
  );
}

/**
 * The headline of the readiness gate. When the projection carries raw block codes the
 * headline names the root cause and its next step, and the rest sit one click away; without
 * raw codes it prints the backend's own sentence unchanged.
 */
function GateHeadline({
  model,
  accountFlow,
  balanceMasked,
  accountFlowAction,
  orderControlAvailable,
  unresolvedOrderCount,
  recoveryReason,
  buyRefusals = [],
}: {
  model: GateModel;
  accountFlow: AutomationExternalAccountFlowProjection | null | undefined;
  balanceMasked: boolean;
  orderControlAvailable?: boolean | null;
  unresolvedOrderCount?: number | null;
  recoveryReason?: string | null;
  buyRefusals?: readonly string[];
  accountFlowAction?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const { headline } = model;
  // Overlays (auth expired, control stale) turn the glyph to unknown; a ladder would read as
  // current there, so it is withheld.
  // Buy refusals storage applies at admission are not in the readiness projection; the server band
  // adds them, so the ladder does too, and an entry the gate allows still reads as blocked.
  const refused = headline.glyph !== 'unknown' && headline.canEnter && buyRefusals.length > 0;
  const ladder =
    headline.glyph === 'unknown' || (headline.canEnter && !refused)
      ? null
      : deriveCauseLadder([...headline.rawReasons, ...buyRefusals], { orderControlAvailable, unresolvedOrderCount, recoveryReason });
  if (!ladder) {
    return (
      <p
        title={headline.text}
        className="h-8 px-3 flex items-center text-body font-semibold border-b border-[var(--border)]"
      >
        <StatusGlyph kind={headline.glyph} label={headline.text} />
      </p>
    );
  }
  // The first three causes are always shown, root first, each with its one-line next step.
  // Only the remainder is collapsed, and the control says how many are left.
  const all = [ladder.root, ...ladder.rest];
  // A code this build cannot name is never collapsed: it is always shown, with its raw code.
  const isShown = (cause: Cause, index: number) => index < VISIBLE_CAUSES || !cause.known;
  const shown = all.filter(isShown);
  const hidden = all.filter((cause, index) => !isShown(cause, index));
  const rows = open ? all : shown;
  return (
    <div data-testid="cause-ladder" className="border-b border-[var(--border)]">
      <div className="min-h-8 px-3 flex items-center justify-between gap-3">
        <p className="min-w-0 text-body font-semibold" title={headline.text}>
          <StatusGlyph
            kind={headline.glyph}
            label={refused ? '신규 진입 차단' : verdictOf(headline.text)}
            className="items-start [&>span:last-child]:whitespace-normal"
          />
        </p>
        {hidden.length > 0 ? (
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen((value) => !value)}
            className="shrink-0 h-6 px-2 rounded border border-[var(--border-strong)] text-caption hover:border-[var(--primary)]"
          >
            {open ? '접기' : `외 ${hidden.length}건`}
          </button>
        ) : null}
      </div>
      <ol aria-label="차단 사유" className="px-3 pb-2 space-y-1 text-caption">
        {rows.map((cause, index) => (
          <li key={cause.key} className="flex flex-wrap items-baseline gap-x-2">
            <span className="font-semibold text-[var(--foreground)]">
              {index === 0 ? `근본 원인 · ${cause.label}` : cause.label}
            </span>
            {cause.action ? <span className="text-[var(--muted-foreground)]">{cause.action}</span> : null}
            <CauseCodes cause={cause} />
            {cause.key === 'account_flow' ? (
              <span className="basis-full">
                <AccountFlowFactList flow={accountFlow} masked={balanceMasked} hasAction={Boolean(accountFlowAction)} />
                {accountFlowAction ? <span className="block pt-1">{accountFlowAction}</span> : null}
              </span>
            ) : null}
          </li>
        ))}
      </ol>
    </div>
  );
}

export function ReadinessGate({
  model,
  accountFlow,
  balanceMasked = true,
  accountFlowAction,
  orderControlAvailable,
  unresolvedOrderCount,
  recoveryReason,
  buyRefusals,
}: {
  model: GateModel;
  accountFlow?: AutomationExternalAccountFlowProjection | null;
  balanceMasked?: boolean;
  /** The session's own counts, so a generic reconciliation code is not shown with zero open orders. */
  unresolvedOrderCount?: number | null;
  recoveryReason?: string | null;
  /** Codes from `buyRefusals(session)`: entry-only refusals the gate does not carry. */
  buyRefusals?: readonly string[];
  /** `live_order_control_available`: with a send gate, LIVE_TRADING_DISABLED means the gate is off. */
  orderControlAvailable?: boolean | null;
  /** The "acknowledge deposit/withdrawal" entry, shown in the account-flow row. */
  accountFlowAction?: ReactNode;
}) {
  return (
    <section aria-label="신규 진입 준비도" className="shrink-0 border-b border-[var(--border)]">
      <GateHeadline
        model={model}
        accountFlow={accountFlow}
        balanceMasked={balanceMasked}
        accountFlowAction={accountFlowAction}
        orderControlAvailable={orderControlAvailable}
        unresolvedOrderCount={unresolvedOrderCount}
        recoveryReason={recoveryReason}
        buyRefusals={buyRefusals}
      />
      <dl className="min-h-[68px] grid grid-cols-6 divide-x divide-[var(--border)]">
        {model.cells.map((cell) => {
          const { value, detail } = cellLines(cell);
          // State words may take two lines in a narrow column; amounts never wrap.
          const text = cell.maskedSensitive ? (
            value
          ) : (
            <span className="block whitespace-normal leading-tight line-clamp-2">{value}</span>
          );
          return (
            <div key={cell.id} className="min-w-0 px-2 py-1.5 flex flex-col justify-center gap-0.5">
              <dt className="text-caption text-[var(--meta)] truncate">{cell.title}</dt>
              <dd className="text-body font-semibold num whitespace-nowrap overflow-hidden" title={value}>
                {cell.glyph ? <StatusGlyph kind={cell.glyph} label={text} /> : text}
              </dd>
              <dd className="text-caption text-[var(--meta)] truncate" title={detail}>
                {detail}
              </dd>
            </div>
          );
        })}
      </dl>
    </section>
  );
}
