import type { PositionManagementDto } from '@/lib/contracts';
import type {
  ManagementReason,
  ManagementReasonCode,
  ManagementStatus,
  PositionManagement,
} from './types';

export interface PositionManagementOverlay {
  /** Client-local shell emergency-stop latch (may arrive ahead of the bundle read). */
  emergencyLatched?: boolean;
  /** Client-local bundle read staleness or refresh failure. */
  viewStale?: boolean;
}

/**
 * Thin UI adapter for Rust-computed `PositionManagementDto` (`live_status_builder::management`).
 *
 * Domain rules (holding classification, loss-limit waivers, protective-stop eligibility,
 * freshness and admission codes) live exclusively in Rust. This adapter fails closed when the
 * projection is missing and applies ONLY client-local overlays (`emergencyLatched`, `viewStale`).
 */
export function resolvePositionManagement(
  dto: PositionManagementDto | null | undefined,
  overlay: PositionManagementOverlay = {},
): PositionManagement {
  if (!dto) {
    return {
      status: 'at-risk',
      position: 'unknown',
      reasons: [{ code: 'POSITION_UNKNOWN', severity: 'at-risk', detail: 'missing-server-projection' }],
      notes: [],
      stopLoss: 'unknown',
      lastFinalizedAgeSeconds: null,
      maxFeedAgeSeconds: 0,
      maxFeedAgeSource: 'session',
      lastFinalizedCandleAt: null,
      recoveryReason: null,
      sessionState: 'UNKNOWN',
      canResume: null,
      orderControlAvailable: null,
      protectiveStop: false,
    };
  }

  const reasons: ManagementReason[] = dto.reasons.map((reason) => ({
    code: reason.code as ManagementReasonCode,
    severity: reason.severity,
    detail: reason.detail ?? null,
  }));
  let status: ManagementStatus = dto.status;
  let protectiveStop = dto.protective_stop;

  if (overlay.emergencyLatched && !reasons.some((reason) => reason.code === 'EMERGENCY_LATCHED')) {
    reasons.unshift({ code: 'EMERGENCY_LATCHED', severity: 'unmanaged', detail: null });
    protectiveStop = false;
    if (dto.position === 'held') {
      status = 'unmanaged';
    }
  }

  if (overlay.viewStale) {
    if (!reasons.some((reason) => reason.code === 'VIEW_STALE')) {
      reasons.push({ code: 'VIEW_STALE', severity: 'at-risk', detail: null });
    }
    if (dto.position === 'none') {
      status = 'at-risk';
      if (!reasons.some((reason) => reason.code === 'POSITION_UNKNOWN')) {
        reasons.unshift({ code: 'POSITION_UNKNOWN', severity: 'at-risk', detail: 'view-stale' });
      }
    } else if (status === 'managed') {
      status = 'at-risk';
    }
  }

  return {
    status,
    position: dto.position,
    reasons,
    notes: [],
    stopLoss: dto.stop_loss,
    lastFinalizedAgeSeconds: dto.last_finalized_age_seconds ?? null,
    maxFeedAgeSeconds: dto.max_feed_age_seconds,
    maxFeedAgeSource: 'session',
    lastFinalizedCandleAt: dto.last_finalized_candle_at ?? null,
    recoveryReason: dto.recovery_reason ?? null,
    sessionState: String(dto.session_state),
    canResume: dto.can_resume ?? null,
    orderControlAvailable: dto.order_control_available ?? null,
    protectiveStop,
  };
}
