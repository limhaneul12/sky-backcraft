import type React from 'react';
import type { LiveOpsGlyph } from '@/lib/liveops/labels';

/** One shape, one meaning. Models in `lib/liveops` emit these seven literals. */
export type StatusGlyphKind = LiveOpsGlyph;

const GLYPHS: Record<StatusGlyphKind, { shape: string; color: string }> = {
  ok: { shape: '●', color: 'text-[var(--success)]' },
  off: { shape: '○', color: 'text-[var(--muted-foreground)]' },
  warn: { shape: '▲', color: 'text-[var(--warning)]' },
  error: { shape: '◆', color: 'text-[var(--error)]' },
  estop: { shape: '■', color: 'text-[var(--error)]' },
  live: { shape: '▶', color: '' },
  unknown: { shape: '?', color: 'text-[var(--muted-foreground)]' },
};

export function StatusGlyph({
  kind,
  label,
  inherit = false,
  className = '',
}: {
  kind: StatusGlyphKind;
  /** Korean state name. Required: the shape never carries meaning alone. */
  label: React.ReactNode;
  /** Use the surrounding text color, e.g. on a solid authority fill. */
  inherit?: boolean;
  className?: string;
}) {
  const glyph = GLYPHS[kind];
  return (
    <span data-glyph={kind} className={`inline-flex items-center gap-1 min-w-0 ${className}`}>
      <span aria-hidden="true" className={`shrink-0 ${inherit ? '' : glyph.color}`}>
        {glyph.shape}
      </span>
      <span className="truncate">{label}</span>
    </span>
  );
}
