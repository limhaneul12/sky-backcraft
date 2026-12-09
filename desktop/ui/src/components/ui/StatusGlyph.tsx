import type React from 'react';
import type { LiveOpsGlyph } from '@/lib/liveops/labels';

/**
 * One shape, one meaning. The seven `lib/liveops` glyph literals plus three shapes for states
 * the shared status language adds: a blocked admission, a last-known (stale) value and work
 * in progress. A shape is never reused for a second meaning, whatever its colour.
 */
export type StatusGlyphKind = LiveOpsGlyph | 'blocked' | 'stale' | 'progress';

const GLYPHS: Record<StatusGlyphKind, { shape: string; color: string }> = {
  ok: { shape: '●', color: 'text-[var(--ok)]' },
  off: { shape: '○', color: 'text-[var(--muted-foreground)]' },
  warn: { shape: '▲', color: 'text-[var(--warn)]' },
  error: { shape: '◆', color: 'text-[var(--error)]' },
  estop: { shape: '■', color: 'text-[var(--error)]' },
  live: { shape: '▶', color: '' },
  unknown: { shape: '?', color: 'text-[var(--unknown)]' },
  blocked: { shape: '⊘', color: 'text-[var(--warn)]' },
  // U+25CC is a ring of tiny dots; it is drawn larger than the other shapes to stay legible.
  stale: { shape: '◌', color: 'text-[var(--warn)] text-[1.25em] leading-none' },
  progress: { shape: '◔', color: 'text-[var(--primary)]' },
};

export function glyphShape(kind: StatusGlyphKind): string {
  return GLYPHS[kind].shape;
}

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
      <span aria-hidden="true" className={`shrink-0 font-bold ${inherit ? '' : glyph.color}`}>
        {glyph.shape}
      </span>
      <span className="truncate">{label}</span>
    </span>
  );
}
