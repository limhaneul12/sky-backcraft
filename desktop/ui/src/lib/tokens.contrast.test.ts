import { describe, expect, it } from 'vitest';
import CSS from '../index.css?raw';

/**
 * Pins the contrast floor of the colour tokens in `index.css`. The test reads the
 * stylesheet itself, so a token edit that breaks a pair fails here instead of in review.
 * Text pairs need 4.5:1 (WCAG 1.4.3), control boundaries and glyphs 3:1 (WCAG 1.4.11).
 */

type Theme = 'dark' | 'light';

function blockOf(selector: string): string {
  const start = CSS.indexOf(selector);
  if (start < 0) throw new Error(`selector not found: ${selector}`);
  const open = CSS.indexOf('{', start);
  const close = CSS.indexOf('\n}', open);
  return CSS.slice(open + 1, close);
}

function declarations(block: string): Map<string, string> {
  const out = new Map<string, string>();
  for (const match of block.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/g)) {
    out.set(match[1] as string, (match[2] as string).trim());
  }
  return out;
}

const DARK = declarations(blockOf(':root,\n:root[data-theme="dark"]'));
const LIGHT_OVERRIDES = declarations(blockOf(':root[data-theme="light"]'));

function token(theme: Theme, name: string): string {
  let value = (theme === 'light' ? LIGHT_OVERRIDES.get(name) : undefined) ?? DARK.get(name);
  for (let hops = 0; value?.startsWith('var('); hops += 1) {
    if (hops > 4) throw new Error(`alias loop at ${name}`);
    const inner = /var\((--[a-z0-9-]+)\)/.exec(value)?.[1] as string;
    value = (theme === 'light' ? LIGHT_OVERRIDES.get(inner) : undefined) ?? DARK.get(inner);
  }
  if (!value || !/^#[0-9a-f]{6}$/i.test(value)) {
    throw new Error(`token ${name} (${theme}) is not a solid #rrggbb colour: ${String(value)}`);
  }
  return value;
}

function luminance(hex: string): number {
  const channel = (offset: number) => {
    const c = Number.parseInt(hex.slice(offset, offset + 2), 16) / 255;
    return c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
}

export function contrastRatio(a: string, b: string): number {
  const la = luminance(a);
  const lb = luminance(b);
  return (Math.max(la, lb) + 0.05) / (Math.min(la, lb) + 0.05);
}

const WHITE = '#ffffff';

/** [foreground token, background token, minimum ratio]. A raw `#hex` is used as is. */
const PAIRS: readonly (readonly [string, string, number])[] = [
  // primary and secondary text on every surface
  ['--foreground', '--card', 4.5],
  ['--foreground', '--elevated', 4.5],
  ['--foreground', '--background', 4.5],
  ['--foreground', '--sidebar', 4.5],
  ['--muted-foreground', '--card', 4.5],
  ['--muted-foreground', '--elevated', 4.5],
  ['--muted-foreground', '--background', 4.5],
  ['--muted-foreground', '--sidebar', 4.5],
  ['--meta', '--card', 4.5],
  ['--meta', '--elevated', 4.5],
  ['--meta', '--background', 4.5],
  ['--meta', '--sidebar', 4.5],
  ['--meta', '--content', 4.5],
  // action
  ['--primary', '--card', 4.5],
  ['--primary-foreground', '--primary', 4.5],
  // state text on the surfaces it appears on
  ['--ok', '--card', 4.5],
  ['--ok', '--sidebar', 4.5],
  ['--warn', '--card', 4.5],
  ['--warn', '--elevated', 4.5],
  ['--warn', '--sidebar', 4.5],
  ['--error-text', '--card', 4.5],
  ['--error-text', '--sidebar', 4.5],
  ['--unknown', '--card', 4.5],
  ['--info-text', '--card', 4.5],
  // state text on its own tint, and primary text on every tint
  ['--ok', '--ok-tint', 4.5],
  ['--warn', '--warn-tint', 4.5],
  ['--error-text', '--err-tint', 4.5],
  ['--info-text', '--info-tint', 4.5],
  ['--unknown', '--unknown-tint', 4.5],
  ['--foreground', '--ok-tint', 4.5],
  ['--foreground', '--warn-tint', 4.5],
  ['--foreground', '--err-tint', 4.5],
  ['--foreground', '--info-tint', 4.5],
  ['--muted-foreground', '--warn-tint', 4.5],
  ['--muted-foreground', '--err-tint', 4.5],
  // control boundaries and state glyphs are non-text content: 3:1
  ['--border-control', '--card', 3],
  ['--border-control', '--background', 3],
  ['--border-control', '--elevated', 3],
  ['--primary', '--background', 3],
  ['--error', '--card', 3],
  // solid fills carry white text
  [WHITE, '--fault-solid', 4.5],
  [WHITE, '--estop', 4.5],
  [WHITE, '--live-solid', 4.5],
  // direction of a price or PnL
  ['--dir-up', '--card', 4.5],
  ['--dir-down', '--card', 4.5],
  ['--dir-up', '--background', 4.5],
  ['--dir-down', '--background', 4.5],
];

const resolveColour = (theme: Theme, name: string) => (name.startsWith('#') ? name : token(theme, name));

describe('colour token contrast floor', () => {
  for (const theme of ['dark', 'light'] as const) {
    describe(theme, () => {
      for (const [fg, bg, minimum] of PAIRS) {
        it(`${fg} on ${bg} is at least ${minimum}:1`, () => {
          const ratio = contrastRatio(resolveColour(theme, fg), resolveColour(theme, bg));
          expect(ratio, `${fg} on ${bg} (${theme}) = ${ratio.toFixed(2)}`).toBeGreaterThanOrEqual(minimum);
        });
      }
    });
  }

  it('keeps the deprecated subtle-foreground token an alias of meta', () => {
    for (const theme of ['dark', 'light'] as const) {
      expect(token(theme, '--subtle-foreground')).toBe(token(theme, '--meta'));
    }
  });

  it('computes WCAG ratios correctly', () => {
    expect(contrastRatio('#000000', '#ffffff')).toBeCloseTo(21, 5);
    expect(contrastRatio('#777777', '#ffffff')).toBeCloseTo(4.48, 2);
  });
});
