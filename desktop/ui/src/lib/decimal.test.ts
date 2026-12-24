import { describe, expect, it } from 'vitest';
import {
  MASKED_PLACEHOLDER,
  UNAVAILABLE_PLACEHOLDER,
  compareDecimalStrings,
  decimalSign,
  formatClock,
  formatKrw,
  formatPercentFromRatio,
  formatPrice,
  formatQty,
  parseDecimal,
} from './decimal';

describe('strict decimal helpers', () => {
  it('never coerces missing, empty, NaN, or invalid values to zero', () => {
    expect(parseDecimal(null)).toBeNull();
    expect(parseDecimal(undefined)).toBeNull();
    expect(parseDecimal('')).toBeNull();
    expect(parseDecimal('   ')).toBeNull();
    expect(parseDecimal('not-a-number')).toBeNull();
    expect(parseDecimal(Number.NaN)).toBeNull();
    expect(parseDecimal(Number.POSITIVE_INFINITY)).toBeNull();

    expect(formatKrw(null)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatKrw(undefined, { signed: true, decimals: 2 })).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatQty('')).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatPercentFromRatio(null)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(decimalSign(null)).toBe('unknown');
  });

  it('preserves high-precision Decimal strings beyond JS MAX_SAFE_INTEGER', () => {
    const huge = '9007199254740993123.45';
    expect(formatKrw(huge, { decimals: 2 })).toBe('₩9,007,199,254,740,993,123.45');
  });

  it('formats signed KRW, negative values, ratios, and privacy masking accurately', () => {
    expect(formatKrw('79150.5', { signed: true, decimals: 2 })).toBe('+₩79,150.50');
    expect(formatKrw('-12400.25', { signed: true, decimals: 2 })).toBe('−₩12,400.25');
    expect(formatKrw('0', { signed: true, decimals: 2 })).toBe('₩0.00');
    expect(formatKrw('10412500', { masked: true })).toBe(MASKED_PLACEHOLDER);
    // Missing values stay unavailable even when privacy mask is enabled
    expect(formatKrw(null, { masked: true })).toBe(UNAVAILABLE_PLACEHOLDER);

    expect(formatPercentFromRatio('0.1482', { signed: true })).toBe('+14.82%');
    expect(formatPercentFromRatio('-0.0514', { signed: true })).toBe('−5.14%');
    expect(formatQty('0.04120000')).toBe('0.0412');
  });

  it('compares Decimal strings exactly and sorts unavailable values last', () => {
    const sortedDesc = [null, '10.0000000001', '10.0000000002', '-5', undefined].sort((a, b) =>
      compareDecimalStrings(a, b, 'desc'),
    );
    expect(sortedDesc).toEqual(['10.0000000002', '10.0000000001', '-5', null, undefined]);
  });
});

describe('KST clock formatting', () => {
  it('rolls the date over at midnight Seoul time', () => {
    expect(formatClock('2026-12-09T15:00:00Z')).toBe('12-10 00:00:00');
    expect(formatClock('2026-12-09T14:59:59Z')).toBe('12-09 23:59:59');
  });

  it('keeps missing input missing and returns an unparseable value unchanged', () => {
    expect(formatClock(null)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatClock(undefined)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatClock('')).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatClock('not-a-time')).toBe('not-a-time');
  });

});

describe('formatPrice', () => {
  it('keeps every digit the projection gave and never rounds to whole won', () => {
    expect(formatPrice('100000000')).toBe('₩100,000,000');
    expect(formatPrice('0.00001234')).toBe('₩0.00001234');
    expect(formatPrice('1234.50')).toBe('₩1,234.5');
  });
  it('shows a missing price as missing and a masked price as masked', () => {
    expect(formatPrice(null)).toBe('—');
    expect(formatPrice(undefined)).toBe('—');
    expect(formatPrice('1', { masked: true })).toBe('••••••');
  });
});
