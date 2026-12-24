import { describe, expect, it } from 'vitest';
import { classifyControl } from './controlFreshness';

describe('controlFreshness.ts — categories & 20s stale boundary', () => {
  it('uses CONTROL_STALE_MS = 20_000', () => {
    expect(
      classifyControl({
        isLoading: true,
        isError: false,
        isFetching: true,
        hasData: false,
        observedAtMs: null,
        nowMs: 100_000,
      }).label,
    ).toBe('로딩');

    expect(
      classifyControl({
        isLoading: false,
        isError: true,
        isFetching: false,
        hasData: false,
        observedAtMs: null,
        nowMs: 100_000,
      }).label,
    ).toBe('실패');

    // Exact 20,000ms -> 확인됨
    expect(
      classifyControl({
        isLoading: false,
        isError: false,
        isFetching: false,
        hasData: true,
        observedAtMs: 80_000,
        nowMs: 100_000,
      }),
    ).toMatchObject({ kind: 'CONFIRMED', label: '확인됨', isStale: false });

    // 20,001ms idle -> stale, labelled with its age
    expect(
      classifyControl({
        isLoading: false,
        isError: false,
        isFetching: false,
        hasData: true,
        observedAtMs: 79_999,
        nowMs: 100_000,
      }),
    ).toMatchObject({ kind: 'STALE', label: '갱신 20초 전', isStale: true });
  });
});
