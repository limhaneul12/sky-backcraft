import type {
  AutomationSessionView,
  LiveRosterRowDto,
  LiveRosterStatusViewDto,
} from '@/lib/contracts';
import type { LiveOpsGlyph } from './labels';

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

const BACKEND_SEND_OFF = 'LIVE · 전송 OFF';
const SEND_UNVERIFIED = 'LIVE · 전송 미확인';

/**
 * The roster's mode label is worded by the server from a plain boolean that is `false` when no
 * control service answered. When this screen has no current, undisputed read of the switch, a
 * LIVE row that says OFF is replaced by the unverified wording; ON and MOCK rows are untouched.
 */
export function markSendUnverified(row: RosterRowModel): RosterRowModel {
  const view = row.statusView;
  if (!view.modeLabel.includes(BACKEND_SEND_OFF) && !view.combinedLabel.includes(BACKEND_SEND_OFF)) return row;
  return {
    ...row,
    statusView: {
      ...view,
      modeLabel: view.modeLabel.split(BACKEND_SEND_OFF).join(SEND_UNVERIFIED),
      combinedLabel: view.combinedLabel.split(BACKEND_SEND_OFF).join(SEND_UNVERIFIED),
    },
  };
}
