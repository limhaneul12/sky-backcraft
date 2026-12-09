import { describe, expect, it } from 'vitest';
import {
  MASKED_PLACEHOLDER,
  UNAVAILABLE_PLACEHOLDER,
  buildExactDecimalCsv,
  compareDecimalStrings,
  decimalSign,
  exactDecimalCell,
  formatBytes,
  formatClock,
  formatKrw,
  formatKstDate,
  formatPercentFromRatio,
  formatQty,
  formatSignedKrw,
  formatUtcDetail,
  formatUtcShort,
  parseDecimal,
  ratioPercent,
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
    expect(formatSignedKrw(undefined)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatQty('')).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatPercentFromRatio(null)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(decimalSign(null)).toBe('unknown');
    expect(exactDecimalCell(null)).toBe('UNAVAILABLE');
  });

  it('preserves high-precision Decimal strings beyond JS MAX_SAFE_INTEGER', () => {
    const huge = '9007199254740993123.45';
    expect(formatKrw(huge, { decimals: 2 })).toBe('₩9,007,199,254,740,993,123.45');
    expect(exactDecimalCell(huge)).toBe('9007199254740993123.45');
  });

  it('formats signed KRW, negative values, ratios, and privacy masking accurately', () => {
    expect(formatSignedKrw('79150.5')).toBe('+₩79,150.50');
    expect(formatSignedKrw('-12400.25')).toBe('−₩12,400.25');
    expect(formatSignedKrw('0')).toBe('₩0.00');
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

  it('builds RFC-4180 CSV preserving exact Decimal strings without display rounding', () => {
    const csv = buildExactDecimalCsv(
      ['run_id', 'pnl', 'missing'],
      [['run-1', exactDecimalCell('1482190.428917'), null]],
    );
    expect(csv).toBe('run_id,pnl,missing\r\nrun-1,1482190.428917,UNAVAILABLE\r\n');
  });

  it('computes ratioPercent and byte formatting cleanly', () => {
    expect(ratioPercent('250', '1000')).toBe(25);
    expect(ratioPercent('1500', '1000')).toBe(100);
    expect(ratioPercent('10', '0')).toBeNull();
    expect(formatBytes(1024 * 1024 * 284)).toBe('284.0 MiB');
    expect(formatBytes(1024 * 1024 * 1024)).toBe('1.00 GiB');
  });
});

describe('KST clock formatting', () => {
  it('rolls the date over at midnight Seoul time', () => {
    expect(formatClock('2026-12-09T15:00:00Z')).toBe('12-10 00:00:00');
    expect(formatClock('2026-12-09T14:59:59Z')).toBe('12-09 23:59:59');
  });

  it('uses a 24-hour clock with no 24:00 and no DST shift in any month', () => {
    expect(formatClock('2026-07-01T15:00:00Z')).toBe('07-02 00:00:00');
    expect(formatClock('2026-01-01T03:04:05Z')).toBe('01-01 12:04:05');
  });

  it('adds the year and the zone only when asked', () => {
    expect(formatClock('2026-12-09T15:00:00Z', { year: true })).toBe('2026-12-10 00:00:00');
    expect(formatClock('2026-12-09T15:00:00Z', { year: true, zone: true })).toBe('2026-12-10 00:00:00 KST');
    expect(formatClock('2026-12-09T15:00:00Z', { zone: true })).toBe('12-10 00:00:00 KST');
  });

  it('keeps missing input missing and returns an unparseable value unchanged', () => {
    expect(formatClock(null)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatClock(undefined)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatClock('')).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatClock('not-a-time')).toBe('not-a-time');
  });

  it('formats the KST calendar date and the UTC hover detail', () => {
    expect(formatKstDate('2026-12-09T15:00:00Z')).toBe('2026-12-10');
    expect(formatKstDate('2026-12-09T14:59:59Z')).toBe('2026-12-09');
    expect(formatKstDate(null)).toBe(UNAVAILABLE_PLACEHOLDER);
    expect(formatUtcDetail('2026-12-09T15:00:00Z')).toBe('2026-12-09 15:00:00 UTC');
    expect(formatUtcDetail(null)).toBe(UNAVAILABLE_PLACEHOLDER);
  });

  it('keeps the legacy UTC formatter unchanged until its call sites move', () => {
    expect(formatUtcShort('2026-12-09T15:00:00Z')).toBe('12-09 15:00:00Z');
  });
});
