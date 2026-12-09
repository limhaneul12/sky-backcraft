import Decimal from 'decimal.js';

Decimal.set({
  precision: 40,
  rounding: Decimal.ROUND_HALF_UP,
});

export type DecimalInput = string | number | Decimal | null | undefined;

export const MASKED_PLACEHOLDER = '••••••';
export const UNAVAILABLE_PLACEHOLDER = '—';

/**
 * Parses a Decimal string/number without silently coercing null/undefined/blank/NaN to 0.
 */
export function parseDecimal(value: DecimalInput): Decimal | null {
  if (value === null || value === undefined) {
    return null;
  }
  if (value instanceof Decimal) {
    return value.isFinite() ? value : null;
  }
  if (typeof value === 'number') {
    if (!Number.isFinite(value)) {
      return null;
    }
    return new Decimal(value);
  }
  const trimmed = value.trim();
  if (trimmed.length === 0) {
    return null;
  }
  try {
    const parsed = new Decimal(trimmed);
    return parsed.isFinite() ? parsed : null;
  } catch {
    return null;
  }
}

/**
 * Formats integer and fractional parts with comma grouping strictly via string ops on Decimal.
 */
function groupDecimalString(fixed: string): string {
  const negative = fixed.startsWith('-');
  const unsigned = negative ? fixed.slice(1) : fixed;
  const dotIdx = unsigned.indexOf('.');
  const intPart = dotIdx === -1 ? unsigned : unsigned.slice(0, dotIdx);
  const fracPart = dotIdx === -1 ? '' : unsigned.slice(dotIdx);
  const groupedInt = intPart.replace(/\B(?=(\d{3})+(?!\d))/g, ',');
  return `${negative ? '−' : ''}${groupedInt}${fracPart}`;
}

/**
 * Formats a non-negative or signed KRW amount using Decimal precision.
 * Never coerces missing/invalid values to 0.
 */
export function formatKrw(
  value: DecimalInput,
  options?: {
    decimals?: number;
    signed?: boolean;
    masked?: boolean;
    unavailableText?: string;
    includeSymbol?: boolean;
  },
): string {
  const unavailable = options?.unavailableText ?? UNAVAILABLE_PLACEHOLDER;
  const parsed = parseDecimal(value);
  if (parsed === null) {
    return unavailable;
  }
  if (options?.masked) {
    return MASKED_PLACEHOLDER;
  }
  const decimals = options?.decimals ?? 0;
  const includeSymbol = options?.includeSymbol ?? true;
  const symbol = includeSymbol ? '₩' : '';
  const absFixed = parsed.abs().toFixed(decimals);
  const grouped = groupDecimalString(absFixed);

  if (parsed.isNeg()) {
    return `−${symbol}${grouped}`;
  }
  if (options?.signed && parsed.gt(0)) {
    return `+${symbol}${grouped}`;
  }
  return `${symbol}${grouped}`;
}

/**
 * A KRW unit price exactly as the projection gave it: grouped integer part, fraction kept
 * digit for digit. `formatKrw` rounds to whole won, which is wrong for a price quoted to
 * several decimals.
 */
export function formatPrice(
  value: DecimalInput,
  options?: { masked?: boolean; unavailableText?: string },
): string {
  const parsed = parseDecimal(value);
  if (parsed === null) {
    return options?.unavailableText ?? UNAVAILABLE_PLACEHOLDER;
  }
  if (options?.masked) {
    return MASKED_PLACEHOLDER;
  }
  const grouped = groupDecimalString(parsed.abs().toFixed());
  return `${parsed.isNeg() ? '−' : ''}₩${grouped}`;
}

export function formatSignedKrw(
  value: DecimalInput,
  options?: { decimals?: number; masked?: boolean; unavailableText?: string },
): string {
  return formatKrw(value, {
    decimals: options?.decimals ?? 2,
    signed: true,
    masked: options?.masked,
    unavailableText: options?.unavailableText,
  });
}

export function formatQty(
  value: DecimalInput,
  options?: { maxDecimals?: number; masked?: boolean; unavailableText?: string },
): string {
  const unavailable = options?.unavailableText ?? UNAVAILABLE_PLACEHOLDER;
  const parsed = parseDecimal(value);
  if (parsed === null) {
    return unavailable;
  }
  if (options?.masked) {
    return MASKED_PLACEHOLDER;
  }
  const maxDecimals = options?.maxDecimals ?? 8;
  const fixed = parsed.toFixed(maxDecimals);
  // Trim trailing fractional zeros while keeping integer part intact.
  const trimmed = fixed.includes('.')
    ? fixed.replace(/\.?0+$/, '') || '0'
    : fixed;
  return groupDecimalString(trimmed);
}

/**
 * Formats a ratio (e.g. "0.1482" -> "+14.82%", "-0.0514" -> "−5.14%").
 */
export function formatPercentFromRatio(
  ratio: DecimalInput,
  options?: { decimals?: number; signed?: boolean; unavailableText?: string },
): string {
  const unavailable = options?.unavailableText ?? UNAVAILABLE_PLACEHOLDER;
  const parsed = parseDecimal(ratio);
  if (parsed === null) {
    return unavailable;
  }
  const decimals = options?.decimals ?? 2;
  const pct = parsed.mul(100);
  const absFixed = pct.abs().toFixed(decimals);
  if (pct.isNeg()) {
    return `−${absFixed}%`;
  }
  if (options?.signed && pct.gt(0)) {
    return `+${absFixed}%`;
  }
  return `${absFixed}%`;
}

export function formatBps(value: DecimalInput, unavailableText = UNAVAILABLE_PLACEHOLDER): string {
  const parsed = parseDecimal(value);
  if (parsed === null) {
    return unavailableText;
  }
  const str = parsed.toFixed(2).replace(/\.?0+$/, '');
  return `${str} bps`;
}

/**
 * Exact Decimal comparator: returns -1, 0, 1 for valid numbers; unavailable sorts last.
 */
export function compareDecimalStrings(
  a: DecimalInput,
  b: DecimalInput,
  direction: 'asc' | 'desc' = 'desc',
): number {
  const da = parseDecimal(a);
  const db = parseDecimal(b);
  if (da === null && db === null) return 0;
  if (da === null) return 1;
  if (db === null) return -1;
  const cmp = da.comparedTo(db);
  return direction === 'asc' ? cmp : -cmp;
}

/**
 * Returns sign polarity for styling strictly via Decimal comparison.
 */
export function decimalSign(value: DecimalInput): 'positive' | 'negative' | 'zero' | 'unknown' {
  const parsed = parseDecimal(value);
  if (parsed === null) return 'unknown';
  if (parsed.gt(0)) return 'positive';
  if (parsed.lt(0)) return 'negative';
  return 'zero';
}

/**
 * Computes ratio percentage (0..100 clamped) for risk/quota/storage bars using Decimal.
 */
export function ratioPercent(used: DecimalInput, limit: DecimalInput): number | null {
  const u = parseDecimal(used);
  const l = parseDecimal(limit);
  if (u === null || l === null || l.lte(0)) {
    return null;
  }
  const pct = u.div(l).mul(100);
  if (pct.lt(0)) return 0;
  if (pct.gt(100)) return 100;
  return pct.toNumber();
}

export function formatBytes(bytes: number | null | undefined): string {
  if (bytes === null || bytes === undefined || !Number.isFinite(bytes) || bytes < 0) {
    return UNAVAILABLE_PLACEHOLDER;
  }
  const d = new Decimal(bytes);
  const gib = new Decimal(1024).pow(3);
  const mib = new Decimal(1024).pow(2);
  const kib = new Decimal(1024);
  if (d.gte(gib)) return `${d.div(gib).toFixed(2)} GiB`;
  if (d.gte(mib)) return `${d.div(mib).toFixed(1)} MiB`;
  if (d.gte(kib)) return `${d.div(kib).toFixed(1)} KiB`;
  return `${bytes} B`;
}

/**
 * Formats an exact raw Decimal string for CSV export (never rounded display values).
 */
export function exactDecimalCell(value: DecimalInput): string {
  const parsed = parseDecimal(value);
  if (parsed === null) {
    return 'UNAVAILABLE';
  }
  return parsed.toFixed();
}

/**
 * Escapes RFC 4180 CSV field while preserving exact Decimal strings.
 */
export function csvEscape(value: string | number | boolean | null | undefined): string {
  if (value === null || value === undefined) {
    return 'UNAVAILABLE';
  }
  const raw = String(value);
  if (/[",\r\n]/.test(raw)) {
    return `"${raw.replace(/"/g, '""')}"`;
  }
  return raw;
}

export function buildExactDecimalCsv(
  headers: readonly string[],
  rows: ReadonlyArray<ReadonlyArray<string | number | boolean | null | undefined>>,
): string {
  const lines = [headers.map(csvEscape).join(',')];
  for (const row of rows) {
    lines.push(row.map(csvEscape).join(','));
  }
  return `${lines.join('\r\n')}\r\n`;
}

export function triggerCsvDownload(filename: string, csvContent: string): void {
  const blob = new Blob([csvContent], { type: 'text/csv;charset=utf-8;' });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement('a');
  anchor.href = url;
  anchor.download = filename;
  document.body.appendChild(anchor);
  anchor.click();
  document.body.removeChild(anchor);
  URL.revokeObjectURL(url);
}

/**
 * Generates deterministic-format client request IDs for idempotent CAS mutations.
 */
export function makeRequestId(prefix: string): string {
  const randomPart =
    typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function'
      ? crypto.randomUUID().slice(0, 12)
      : Math.random().toString(16).slice(2, 14);
  return `${prefix}-${Date.now()}-${randomPart}`;
}

export function formatUtcShort(iso: string | null | undefined): string {
  if (!iso) return UNAVAILABLE_PLACEHOLDER;
  const d = new Date(iso);
  if (Number.isNaN(d.getTime())) return iso;
  const mm = String(d.getUTCMonth() + 1).padStart(2, '0');
  const dd = String(d.getUTCDate()).padStart(2, '0');
  const hh = String(d.getUTCHours()).padStart(2, '0');
  const mi = String(d.getUTCMinutes()).padStart(2, '0');
  const ss = String(d.getUTCSeconds()).padStart(2, '0');
  return `${mm}-${dd} ${hh}:${mi}:${ss}Z`;
}

const KST_PARTS = new Intl.DateTimeFormat('en-GB', {
  timeZone: 'Asia/Seoul',
  hourCycle: 'h23',
  year: 'numeric',
  month: '2-digit',
  day: '2-digit',
  hour: '2-digit',
  minute: '2-digit',
  second: '2-digit',
});

type KstFields = Record<'year' | 'month' | 'day' | 'hour' | 'minute' | 'second', string>;

function kstFields(date: Date): KstFields {
  const out: Record<string, string> = {};
  for (const part of KST_PARTS.formatToParts(date)) out[part.type] = part.value;
  return out as KstFields;
}

export interface FormatClockOptions {
  /** Prefix the year (`2026-12-10 00:00:00`). Use it on detail views and for older rows. */
  year?: boolean;
  /** Append the zone name (`... KST`). */
  zone?: boolean;
}

/**
 * Wall-clock time in Korea Standard Time: `MM-DD HH:mm:ss`. The operator reads KST everywhere;
 * UTC and the received clock live in tooltips and the evidence inspector. Missing input stays
 * missing and an unparseable string is returned unchanged so nothing is silently hidden.
 */
export function formatClock(iso: string | null | undefined, options: FormatClockOptions = {}): string {
  if (!iso) return UNAVAILABLE_PLACEHOLDER;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  const f = kstFields(date);
  const body = `${f.month}-${f.day} ${f.hour}:${f.minute}:${f.second}`;
  return `${options.year ? `${f.year}-` : ''}${body}${options.zone ? ' KST' : ''}`;
}

/** The same instant in UTC for hover text: `2026-12-09 15:00:00 UTC`. */
export function formatUtcDetail(iso: string | null | undefined): string {
  if (!iso) return UNAVAILABLE_PLACEHOLDER;
  const date = new Date(iso);
  if (Number.isNaN(date.getTime())) return iso;
  return `${date.toISOString().slice(0, 19).replace('T', ' ')} UTC`;
}

/** KST calendar date (`YYYY-MM-DD`) of an instant. */
export function formatKstDate(iso: string | Date | null | undefined): string {
  if (iso === null || iso === undefined || iso === '') return UNAVAILABLE_PLACEHOLDER;
  const date = iso instanceof Date ? iso : new Date(iso);
  if (Number.isNaN(date.getTime())) return typeof iso === 'string' ? iso : UNAVAILABLE_PLACEHOLDER;
  const f = kstFields(date);
  return `${f.year}-${f.month}-${f.day}`;
}

export function todayKstDate(): string {
  return formatKstDate(new Date());
}

export function todayUtcDate(): string {
  return new Date().toISOString().slice(0, 10);
}
