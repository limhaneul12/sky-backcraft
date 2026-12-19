import type React from 'react';
import { glyphShape, type StatusGlyphKind } from './StatusGlyph';

/**
 * State badge. The tone picks a tint from the status language (ok, warn, err, info, unknown,
 * muted, and the one solid `fault` fill). A badge that stands for a state should also pass a
 * `glyph`: the shape and the label carry the meaning, the hue only reinforces it.
 */
export type BadgeTone = 'ok' | 'warn' | 'err' | 'info' | 'unknown' | 'muted' | 'fault';

const TONE_CLASS: Record<BadgeTone, string> = {
  ok: 'badge-ok',
  warn: 'badge-warn',
  err: 'badge-err',
  info: 'badge-info',
  unknown: 'badge-unknown',
  muted: 'badge-muted',
  fault: 'badge-fault',
};

export function StatusBadge({
  tone = 'muted',
  glyph,
  mono = true,
  className = '',
  title,
  children,
}: {
  tone?: BadgeTone;
  /** Shape drawn before the label. Decorative: the label always names the state. */
  glyph?: StatusGlyphKind;
  mono?: boolean;
  className?: string;
  title?: string;
  children: React.ReactNode;
}) {
  return (
    <span
      title={title}
      className={`${TONE_CLASS[tone]} inline-flex shrink-0 items-center gap-1 whitespace-nowrap px-1.5 py-0.5 rounded text-caption ${
        mono ? 'num' : ''
      } ${className}`}
    >
      {glyph ? (
        <span aria-hidden="true" className="shrink-0">
          {glyphShape(glyph)}
        </span>
      ) : null}
      {children}
    </span>
  );
}
