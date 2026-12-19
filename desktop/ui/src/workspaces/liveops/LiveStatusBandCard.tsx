import { memo } from 'react';
import { StatusGlyph } from '@/components/ui/StatusGlyph';
import { WHO_CAPTION, type BandPrimary, type BandTone, type LiveStatusBand } from './liveStatusView';

/**
 * Ambient when normal (hairline, card surface); Attention otherwise: tint, 3px left bar and a
 * border in the state colour (DESIGN.md, Status Language). A fail-closed block is Attention,
 * not a solid Fault fill.
 */
const SURFACE: Record<BandTone, string> = {
  neutral: 'border-[var(--border)] bg-[var(--card)]',
  warn: 'border-[var(--warn)] bg-[var(--warn-tint)] shadow-[inset_3px_0_0_0_var(--warn)]',
  err: 'border-[var(--error)] bg-[var(--err-tint)] shadow-[inset_3px_0_0_0_var(--error)]',
  unknown: 'border-[var(--unknown)] bg-[var(--unknown-tint)] shadow-[inset_3px_0_0_0_var(--unknown)]',
};

/** Steps that cannot be undone keep the error outline they had; the rest are plain outline buttons. */
const BUTTON =
  'h-9 px-4 rounded border bg-transparent text-body font-semibold whitespace-nowrap disabled:opacity-40';
const BUTTON_TONE = {
  plain: 'border-[var(--border-control)] text-[var(--foreground)] hover:border-[var(--primary)]',
  irreversible: 'border-[var(--error)] text-[var(--error-text)] hover:bg-[var(--err-tint)]',
};

/**
 * What state this is, why, and the one next step. Tone is never carried by colour alone: the
 * glyph shape, the border weight and the words say it too. A disabled step stays visible with its
 * plain reason beside it, so the owner learns what is missing instead of finding no button.
 */
export const LiveStatusBandCard = memo(function LiveStatusBandCard({
  band,
  busy,
  onAction,
}: {
  band: LiveStatusBand;
  busy: boolean;
  onAction: (primary: BandPrimary) => void;
}) {
  const { primary } = band;
  const live = band.alert ? { role: 'alert' } : band.tone !== 'neutral' ? { role: 'status' } : {};
  return (
    <section
      aria-label="실거래 상태"
      data-testid="live-status-band"
      data-kind={band.key}
      data-tone={band.tone}
      className={`shrink-0 mx-3 mt-3 rounded-md border px-4 py-3 flex flex-wrap items-start justify-between gap-x-6 gap-y-3 ${SURFACE[band.tone]}`}
    >
      {/* Keyed by kind so a change of state is a new live region and is announced. */}
      <div key={band.key} {...live} className="min-w-0 flex-1 basis-96 space-y-1">
        <h2 data-testid="band-title" className="text-num-lg font-semibold">
          <StatusGlyph kind={band.glyph} label={band.title} className="items-start [&>span:last-child]:whitespace-normal" />
        </h2>
        <p data-testid="band-cause" className="text-body text-[var(--foreground)]">
          {band.cause}
        </p>
        {band.windowLine ? (
          <p data-testid="band-window" className="text-caption text-[var(--muted-foreground)]">
            {band.windowLine}
          </p>
        ) : null}
      </div>
      <div className="shrink-0 flex flex-col items-end gap-1 max-w-sm">
        {primary ? (
          <>
            <button
              type="button"
              data-testid="band-primary"
              data-action={primary.id.toLowerCase()}
              disabled={!primary.enabled || busy}
              aria-describedby={primary.disabledReason ? 'band-primary-reason' : undefined}
              onClick={() => onAction(primary)}
              className={`${BUTTON} ${primary.id === 'RELEASE' || primary.id === 'ACK' ? BUTTON_TONE.irreversible : BUTTON_TONE.plain}`}
            >
              {primary.label}
            </button>
            {primary.disabledReason ? (
              <p id="band-primary-reason" data-testid="band-primary-reason" className="text-caption text-right text-[var(--foreground)]">
                {primary.disabledReason}
              </p>
            ) : null}
          </>
        ) : null}
        <p data-testid="band-who" className="text-caption text-right text-[var(--muted-foreground)]">
          누가 할 수 있습니까 · {WHO_CAPTION[band.who]}
        </p>
      </div>
    </section>
  );
});
