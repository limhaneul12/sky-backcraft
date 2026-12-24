import { describe, expect, it } from 'vitest';
import type { LiveRosterRowDto, PositionManagementDto } from '@/lib/contracts';
import { heldSession } from '@/test/positionManagement.fixture';
import {
  derivePositionHolding,
  liveHeldPositions,
  resolvePositionManagement,
} from './positionManagement';

function managedDto(overrides: Partial<PositionManagementDto> = {}): PositionManagementDto {
  return {
    status: 'managed',
    position: 'held',
    reasons: [],
    stop_loss: 'armed',
    protective_stop: false,
    max_feed_age_seconds: 120,
    last_finalized_age_seconds: 60,
    last_finalized_candle_at: '2026-12-08T00:00:00Z',
    recovery_reason: null,
    session_state: 'RUNNING',
    can_resume: false,
    order_control_available: true,
    ...overrides,
  };
}

describe('resolvePositionManagement', () => {
  it('fails closed to at-risk / unknown when the server projection is missing', () => {
    const resolved = resolvePositionManagement(null);
    expect(resolved.status).toBe('at-risk');
    expect(resolved.position).toBe('unknown');
    expect(resolved.stopLoss).toBe('unknown');
    expect(resolved.protectiveStop).toBe(false);
    expect(resolved.reasons[0]).toMatchObject({
      code: 'POSITION_UNKNOWN',
      severity: 'at-risk',
      detail: 'missing-server-projection',
    });
  });

  it('passes through the authoritative Rust PositionManagementDto cleanly', () => {
    const resolved = resolvePositionManagement(managedDto({ protective_stop: true }));
    expect(resolved.status).toBe('managed');
    expect(resolved.position).toBe('held');
    expect(resolved.stopLoss).toBe('armed');
    expect(resolved.protectiveStop).toBe(true);
    expect(resolved.maxFeedAgeSeconds).toBe(120);
    expect(resolved.lastFinalizedAgeSeconds).toBe(60);
  });

  it('applies the client-local shell emergency latch overlay to held positions', () => {
    const resolved = resolvePositionManagement(managedDto({ protective_stop: true }), {
      emergencyLatched: true,
    });
    expect(resolved.status).toBe('unmanaged');
    expect(resolved.protectiveStop).toBe(false);
    expect(resolved.reasons[0]).toMatchObject({
      code: 'EMERGENCY_LATCHED',
      severity: 'unmanaged',
    });
  });

  it('degrades managed and flat projections when the screen view is stale', () => {
    const staleManaged = resolvePositionManagement(managedDto(), { viewStale: true });
    expect(staleManaged.status).toBe('at-risk');
    expect(staleManaged.reasons.map((r) => r.code)).toContain('VIEW_STALE');

    const staleFlat = resolvePositionManagement(
      managedDto({ status: 'flat', position: 'none', stop_loss: 'none' }),
      { viewStale: true },
    );
    expect(staleFlat.status).toBe('at-risk');
    expect(staleFlat.reasons.map((r) => r.code)).toEqual(['POSITION_UNKNOWN', 'VIEW_STALE']);
  });
});

describe('liveHeldPositions', () => {
  it('prefers the server-classified LiveRosterRowDto.holding when present', () => {
    const row: LiveRosterRowDto = {
      session: heldSession(),
      strategy_name: 'S3',
      sort_rank: 2,
      status_view: { stop_only: false, has_row_warning: false, has_error: false },
      holding: 'none',
      hard_stop_runs: 'unknown',
    };
    expect(liveHeldPositions([row])).toEqual([]);
    expect(liveHeldPositions([{ ...row, holding: 'held' }])).toHaveLength(1);
  });

  it('falls back to balance and exposure inspection for raw AutomationSessionView lists', () => {
    const session = heldSession();
    expect(derivePositionHolding(session)).toBe('held');
    expect(liveHeldPositions([session])).toHaveLength(1);
    expect(derivePositionHolding(heldSession({ account_risk: null }))).toBe('unknown');
    expect(derivePositionHolding(heldSession({}, { baseTotal: null }))).toBe('held');
  });
});
