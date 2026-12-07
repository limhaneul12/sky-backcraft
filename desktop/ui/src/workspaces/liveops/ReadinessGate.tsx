import type { GateCellModel, GateModel } from '@/lib/liveops/readiness';
import { StatusGlyph } from '@/components/ui/StatusGlyph';

/** Money cells put the used amount on the value line so digits are never clipped by the limit. */
function cellLines(cell: GateCellModel): { value: string; detail: string } {
  const [used, limit] = cell.maskedSensitive ? cell.headline.split(' / ') : [cell.headline];
  return limit
    ? { value: used!, detail: `한도 ${limit} · ${cell.detail}` }
    : { value: cell.headline, detail: cell.detail };
}

export function ReadinessGate({ model }: { model: GateModel }) {
  return (
    <section aria-label="신규 진입 준비도" className="shrink-0 border-b border-[var(--border)]">
      <p
        title={model.headline.text}
        className="h-7 px-3 flex items-center text-[13px] font-semibold border-b border-[var(--border)]"
      >
        <StatusGlyph kind={model.headline.glyph} label={model.headline.text} />
      </p>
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
              <dt className="text-[11px] text-[var(--muted-foreground)] truncate">{cell.title}</dt>
              <dd className="text-[13px] font-semibold num whitespace-nowrap overflow-hidden" title={value}>
                {cell.glyph ? <StatusGlyph kind={cell.glyph} label={text} /> : text}
              </dd>
              <dd className="text-[11px] text-[var(--muted-foreground)] truncate" title={detail}>
                {detail}
              </dd>
            </div>
          );
        })}
      </dl>
    </section>
  );
}
