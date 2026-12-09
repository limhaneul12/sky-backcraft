import type {
  AutomationSessionView,
  LiveRosterRowDto,
  LiveRosterStatusViewDto,
} from '@/lib/contracts';
import type { LiveOpsGlyph } from './labels';
import type { SendResolved } from './sendState';

export type RosterDensity = 'comfortable' | 'standard' | 'compact';

export interface RosterDensityConfig {
  density: RosterDensity;
  lines: 1 | 2;
  rowHeightPx: 52 | 44 | 32;
}

export interface SessionStatusViewModel {
  /** State glyph; null for 'STOPPED' (invariant: 「종료됨」은 도형 없이 단어만). */
  glyph: LiveOpsGlyph | null;
  stateLabel: string;
  /** Mode glyph: 'live' (▶) only when LIVE and liveSendEnabled === true, otherwise null. */
  modeGlyph: LiveOpsGlyph | null;
  modeLabel: string;
  combinedLabel: string;
  /** The resolved switch the row was worded from; absent while the server's own wording is used. */
  sendState?: SendResolved;
  stopOnly: boolean;
  hasRowWarning: boolean;
  hasError: boolean;
}

export interface RosterRowModel {
  session: AutomationSessionView;
  strategyName: string;
  statusView: SessionStatusViewModel;
  /**
   * Backend-computed anomaly-first sort rank:
   * 0 = 대조 필요·장애 (◆)
   * 1 = 행 경고 (▲)
   * 2 = 실행 중 (●)
   * 3 = 일시정지 (○)
   * 4 = 종료됨 (단어만)
   */
  sortRank: 0 | 1 | 2 | 3 | 4;
}

export function adaptRosterStatusView(dto: LiveRosterStatusViewDto): SessionStatusViewModel {
  return {
    glyph: dto.glyph,
    stateLabel: dto.state_label,
    modeGlyph: dto.mode_glyph,
    modeLabel: dto.mode_label,
    combinedLabel: dto.combined_label,
    stopOnly: dto.stop_only,
    hasRowWarning: dto.has_row_warning,
    hasError: dto.has_error,
  };
}

export function adaptRosterRow(dto: LiveRosterRowDto): RosterRowModel {
  return {
    session: dto.session,
    strategyName: dto.strategy_name,
    statusView: adaptRosterStatusView(dto.status_view),
    sortRank: dto.sort_rank,
  };
}

/**
 * Thin UI presentation adapter for `bundle.roster` (already filtered to `LIVE`
 * and sorted anomaly-first by Rust).
 */
export function adaptRoster(
  rows: readonly LiveRosterRowDto[] | null | undefined,
): RosterRowModel[] {
  if (!rows || rows.length === 0) {
    return [];
  }
  return rows.map(adaptRosterRow);
}

/**
 * Pure CSS row-height layout density thresholds:
 * - <= 6: 2 lines, 52px
 * - 7..13: 2 lines, 44px
 * - >= 14: 1 line, 32px
 */
export function rosterDensity(count: number): RosterDensityConfig {
  const n = Math.max(0, Math.floor(count));
  if (n <= 6) {
    return { density: 'comfortable', lines: 2, rowHeightPx: 52 };
  }
  if (n <= 13) {
    return { density: 'standard', lines: 2, rowHeightPx: 44 };
  }
  return { density: 'compact', lines: 1, rowHeightPx: 32 };
}

export const LATCHED_WORD = 'LIVE · 긴급 정지로 전송 차단';

const SEND_WORD: Record<SendResolved, string> = {
  on: 'ON',
  off: 'OFF',
  unknown: '미확인',
  disagree: '미확인',
  settling: '확인 중',
};

/**
 * The row's mode and send wording from typed fields only: the mode (LIVE or MOCK) from the
 * session, the send part from the screen's one resolved switch state. The server's pre-worded
 * `mode_label` and `combined_label` are not used, so a row can never say OFF while the badge is
 * ON, disagrees or is unknown; a MOCK row says nothing about sending.
 */
export function withResolvedSend(row: RosterRowModel, send: SendResolved, latched = false): RosterRowModel {
  const view = row.statusView;
  // With the emergency latch set no order can be sent whatever the switch says, so a row never
  // reads "전송 ON" beside the latch; the switch's real value stays in the header evidence line.
  const modeLabel =
    row.session.mode === 'MOCK' ? 'MOCK' : latched ? LATCHED_WORD : `LIVE · 전송 ${SEND_WORD[send]}`;
  return {
    ...row,
    statusView: {
      ...view,
      modeLabel,
      modeGlyph: row.session.mode === 'LIVE' && send === 'on' && !latched ? 'live' : null,
      combinedLabel: `${modeLabel} · ${view.stateLabel}`,
      sendState: row.session.mode === 'LIVE' ? send : undefined,
    },
  };
}
