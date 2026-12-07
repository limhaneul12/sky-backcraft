import type { LiveOpsGlyph } from './labels';

export const CONTROL_STALE_MS = 20_000;

export type ControlFreshnessKind =
  | 'LOADING'
  | 'FAILED'
  | 'CONFIRMED'
  | 'REVALIDATING'
  | 'STALE';

export interface ControlFreshnessInput {
  isLoading: boolean;
  isError: boolean;
  isFetching: boolean;
  hasData: boolean;
  observedAtMs: number | null;
  nowMs: number;
  /**
   * True when revalidating due to window focus return (or background refetch while data exists).
   * While revalidating on window focus return, do NOT promote to STALE ('미갱신').
   */
  isWindowFocusRevalidating?: boolean;
}

export interface ControlFreshnessView {
  kind: ControlFreshnessKind;
  label: '로딩' | '실패' | '확인됨' | '재검증 중' | '미갱신';
  glyph: LiveOpsGlyph;
  isStale: boolean;
  ageMs: number | null;
}

/**
 * Classifies control query state into 5 deterministic categories:
 * 로딩 / 실패 / 확인됨 / 재검증 중 / 미갱신.
 * Window-focus revalidation never promotes an existing snapshot to 미갱신.
 */
export function classifyControl(input: ControlFreshnessInput): ControlFreshnessView {
  const ageMs =
    input.observedAtMs !== null && Number.isFinite(input.observedAtMs)
      ? Math.max(0, input.nowMs - input.observedAtMs)
      : null;

  if (!input.hasData) {
    if (input.isError && !input.isLoading && !input.isFetching) {
      return {
        kind: 'FAILED',
        label: '실패',
        glyph: 'error',
        isStale: false,
        ageMs: null,
      };
    }
    return {
      kind: 'LOADING',
      label: '로딩',
      glyph: 'unknown',
      isStale: false,
      ageMs: null,
    };
  }

  if (input.isError && !input.isFetching) {
    return {
      kind: 'FAILED',
      label: '실패',
      glyph: 'error',
      isStale: ageMs !== null && ageMs > CONTROL_STALE_MS,
      ageMs,
    };
  }

  if (input.isWindowFocusRevalidating || input.isFetching) {
    return {
      kind: 'REVALIDATING',
      label: '재검증 중',
      glyph: 'ok',
      isStale: false,
      ageMs,
    };
  }

  if (ageMs === null || ageMs > CONTROL_STALE_MS) {
    return {
      kind: 'STALE',
      label: '미갱신',
      glyph: 'unknown',
      isStale: true,
      ageMs,
    };
  }

  return {
    kind: 'CONFIRMED',
    label: '확인됨',
    glyph: 'ok',
    isStale: false,
    ageMs,
  };
}
