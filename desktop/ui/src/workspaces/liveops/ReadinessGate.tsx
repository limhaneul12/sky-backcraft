import { useState } from 'react';
import type { ExternalAccountFlowView } from '@/lib/contracts';
import { deriveCauseLadder, describeAccountFlowDelta, type Cause } from '@/lib/liveops/causes';
import type { GateCellModel, GateModel } from '@/lib/liveops/readiness';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

/** Money cells put the used amount on the value line so digits are never clipped by the limit. */
function cellLines(cell: GateCellModel): { value: string; detail: string } {
  const [used, limit] = cell.maskedSensitive ? cell.headline.split(' / ') : [cell.headline];
  return limit
    ? { value: used!, detail: `한도 ${limit} · ${cell.detail}` }
    : { value: cell.headline, detail: cell.detail };
}

/** "신규 진입 차단 · 사유 5건 — …" keeps only the verdict, so the root cause can take its place. */
function verdictOf(text: string): string {
  const cut = text.search(/ · 사유 \d+건/);
  return cut > 0 ? text.slice(0, cut) : text;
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
}: {
  model: GateModel;
  accountFlow: ExternalAccountFlowView | null | undefined;
  balanceMasked: boolean;
}) {
  const [open, setOpen] = useState(false);
  const { headline } = model;
  // Overlays (auth expired, control stale) turn the glyph to unknown; a ladder would read as
  // current there, so it is withheld.
  const ladder = headline.glyph === 'unknown' || headline.canEnter ? null : deriveCauseLadder(headline.rawReasons);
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
  const { root, rest } = ladder;
  const flowDelta = root.key === 'account_flow' ? describeAccountFlowDelta(accountFlow, balanceMasked) : null;
  const flowBlockers =
    root.key === 'account_flow' ? (accountFlow?.unexplained?.blocked_reasons ?? []) : [];
  return (
    <div data-testid="cause-ladder" className="border-b border-[var(--border)]">
      <div className="min-h-8 px-3 flex items-center justify-between gap-3">
        <p className="min-w-0 text-body font-semibold" title={headline.text}>
          <StatusGlyph
            kind={headline.glyph}
            label={`${verdictOf(headline.text)} · ${root.label}`}
            className="items-start [&>span:last-child]:whitespace-normal"
          />
        </p>
        {rest.length > 0 ? (
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen((value) => !value)}
            className="shrink-0 h-6 px-2 rounded border border-[var(--border-strong)] text-caption hover:border-[var(--primary)]"
          >
            {open ? '접기' : `외 ${rest.length}건`}
          </button>
        ) : null}
      </div>
      {root.action || flowDelta || flowBlockers.length > 0 ? (
        <div className="px-3 pb-1.5 -mt-0.5 space-y-0.5 text-caption text-[var(--muted-foreground)]">
          {root.action ? <p>{root.action}</p> : null}
          {flowDelta ? <p className="num">{flowDelta}</p> : null}
          {flowBlockers.length > 0 ? (
            <p>
              인정 불가 사유 <code className="num select-all">{flowBlockers.join(' · ')}</code>
            </p>
          ) : null}
        </div>
      ) : null}
      {open ? (
        <ul aria-label="전체 사유" className="px-3 pb-2 space-y-1 text-caption">
          {[root, ...rest].map((cause, index) => (
            <li key={cause.key} className="flex flex-wrap items-baseline gap-x-2">
              <span className="font-semibold">{index === 0 ? `근본 원인 · ${cause.label}` : cause.label}</span>
              <CauseCodes cause={cause} />
              {cause.known || index === 0 ? null : (
                <span className="text-[var(--warn)]">이 앱이 알지 못하는 코드</span>
              )}
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}

export function ReadinessGate({
  model,
  accountFlow,
  balanceMasked = true,
}: {
  model: GateModel;
  accountFlow?: ExternalAccountFlowView | null;
  balanceMasked?: boolean;
}) {
  return (
    <section aria-label="신규 진입 준비도" className="shrink-0 border-b border-[var(--border)]">
      <GateHeadline model={model} accountFlow={accountFlow} balanceMasked={balanceMasked} />
      <dl className="h-[68px] grid grid-cols-6 divide-x divide-[var(--border)]">
        {model.cells.map((cell) => {
          const { value, detail } = cellLines(cell);
          // State words may take two lines in a narrow column; amounts never wrap.
          const text = cell.maskedSensitive ? (
            value
          ) : (
            <span className="block whitespace-normal leading-tight line-clamp-2">{value}</span>
          );
          return (
            <div key={cell.id} className="min-w-0 px-2 flex flex-col justify-center gap-0.5">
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
