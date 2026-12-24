import { refreshedAgo } from '@/components/ui/RelativeTime';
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
}

export interface ControlFreshnessView {
  kind: ControlFreshnessKind;
  /** A stale read is labelled with its age ("갱신 59초 전"), never with a bare state word. */
  label: string;
  glyph: LiveOpsGlyph;
  isStale: boolean;
  ageMs: number | null;
}

/**
 * Classifies control query state into 5 deterministic categories:
 * LOADING / FAILED / CONFIRMED / REVALIDATING / STALE.
 * A read in flight never promotes an existing snapshot to STALE; callers pass `isFetching` false
 * once the read has been in flight past CONTROL_STALE_MS since the last answer.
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

  if (input.isFetching) {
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
      label: refreshedAgo(ageMs),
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
