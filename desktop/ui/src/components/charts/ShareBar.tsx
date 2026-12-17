import type React from 'react';

export interface ShareSegment {
  key: string;
  /** Korean name; the legend prints it, so the colour is never the only carrier. */
  label: string;
  /** Segment width in percent of the whole, as a decimal string ("62.5"). */
  widthPct: string;
  /** Printed share, e.g. "62.5%". Omit when the value already says it (a session count). */
  shareText?: string;
  /** Printed amount or count beside the label. */
  value: React.ReactNode;
  /** CSS background of the segment and its legend swatch. */
  fill: string;
  /** Direction or state mark printed before the label (↑ ↓ ▲). Decorative: the label names it. */
  mark?: string;
}

/**
 * One 100%-stacked bar with its own legend. The bar is a single `role="img"` with the full
 * reading in `ariaLabel`; the legend repeats every number as text so nothing hangs on colour.
 * A segment of zero width is not drawn but stays in the legend. Width changes ease over 200ms
 * (the global reduced-motion rule makes them instant).
 */
export function ShareBar({
  ariaLabel,
  segments,
  height = 'h-3',
  testId,
}: {
  ariaLabel: string;
  segments: ShareSegment[];
  height?: string;
  testId?: string;
}) {
  return (
    <div data-testid={testId} className="space-y-1.5">
      <div
        role="img"
        aria-label={ariaLabel}
        className={`flex w-full ${height} gap-px overflow-hidden rounded-sm border border-[var(--border)] bg-[var(--elevated)]`}
      >
        {segments
          .filter((s) => Number(s.widthPct) > 0)
          .map((s) => (
            <div
              key={s.key}
              data-segment={s.key}
              aria-hidden="true"
              className="h-full min-w-[3px] transition-[width] duration-200"
              style={{ width: `${s.widthPct}%`, background: s.fill }}
            />
          ))}
      </div>
      <ul className="flex flex-wrap gap-x-4 gap-y-0.5 text-caption text-[var(--muted-foreground)]">
        {segments.map((s) => (
          <li key={s.key} className="inline-flex items-center gap-1.5">
            <span
              aria-hidden="true"
              className="inline-block h-2.5 w-2.5 shrink-0 rounded-[2px]"
              style={{ background: s.fill }}
            />
            {s.mark ? (
              <span aria-hidden="true" className="font-semibold text-[var(--foreground)]">
                {s.mark}
              </span>
            ) : null}
            <span>{s.label}</span>
            <span className="num text-[var(--foreground)]">{s.value}</span>
            {s.shareText ? <span className="num">{s.shareText}</span> : null}
          </li>
        ))}
      </ul>
    </div>
  );
}
