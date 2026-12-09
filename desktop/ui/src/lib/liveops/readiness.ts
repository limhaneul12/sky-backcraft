import type {
  EntryBlockCategory,
  GateCellDto,
  GateCellIdDto,
  GateModelDto,
} from '@/lib/contracts';
import { formatKrw } from '@/lib/decimal';
import type { ControlFreshnessView } from './controlFreshness';
import type { LiveOpsGlyph } from './labels';
import type { SendResolved } from './sendState';

export type GateCellId = GateCellIdDto;

export interface GateCellModel {
  id: GateCellId;
  title: string;
  glyph: LiveOpsGlyph | null;
  headline: string;
  detail: string;
  maskedSensitive?: boolean;
  rawValueKrw?: string | null;
  rawLimitKrw?: string | null;
  ratioPct?: number | null;
}

export interface GateHeadlineModel {
  glyph: LiveOpsGlyph;
  /** Operational Korean conclusion without leading glyph symbol (pair with StatusGlyph). */
  text: string;
  /** Same conclusion prefixed with its canonical unicode glyph symbol (● / ○ / ■ / ? / ▲ / ◆). */
  textWithGlyph: string;
  reasonCount: number;
  reasons: string[];
  rawReasons: Array<EntryBlockCategory | string>;
  canEnter: boolean;
}

export interface GateModel {
  headline: GateHeadlineModel;
  /** 6 readiness cells evaluated by Rust: 제어·전송 / 실시간 시세 / 주문·대조 / 일일 손실 / 일일 주문·미체결 / 진입 한도. */
  cells: GateCellModel[];
  rawReasons: Array<EntryBlockCategory | string>;
}

export interface GatePresentationOverlay {
  balanceMasked?: boolean;
  authExpired?: boolean;
  controlFreshness?: ControlFreshnessView | null;
  /** The screen's one resolved send state; the 제어·전송 cell follows it, not the server's wording. */
  send?: SendResolved;
}

const GLYPH_CHAR: Record<LiveOpsGlyph, string> = {
  ok: '●',
  off: '○',
  warn: '▲',
  error: '◆',
  estop: '■',
  live: '▶',
  unknown: '?',
};

function withGlyphPrefix(glyph: LiveOpsGlyph, text: string): string {
  return `${GLYPH_CHAR[glyph]} ${text}`;
}

function makePlaceholderCells(): GateCellModel[] {
  return [
    {
      id: 'control_transmission',
      title: '제어·전송',
      glyph: 'unknown',
      headline: '제어 상태 확인 중',
      detail: '서버 응답 대기',
      maskedSensitive: false,
    },
    {
      id: 'realtime_market',
      title: '실시간 시세',
      glyph: 'unknown',
      headline: '시세 확인 중',
      detail: '서버 응답 대기',
      maskedSensitive: false,
    },
    {
      id: 'order_reconciliation',
      title: '주문·대조',
      glyph: 'unknown',
      headline: '주문 상태 확인 중',
      detail: '서버 응답 대기',
      maskedSensitive: false,
    },
    {
      id: 'daily_loss',
      title: '일일 손실',
      glyph: 'unknown',
      headline: '손실 기준 확인 중',
      detail: '서버 응답 대기',
      maskedSensitive: true,
    },
    {
      id: 'daily_notional_open_orders',
      title: '일일 주문·미체결',
      glyph: 'unknown',
      headline: '— / —',
      detail: '서버 응답 대기',
      maskedSensitive: true,
    },
    {
      id: 'entry_quota',
      title: '진입 한도',
      glyph: 'unknown',
      headline: '확인 중',
      detail: '서버 응답 대기',
      maskedSensitive: false,
    },
  ];
}

function adaptGateCell(cell: GateCellDto, balanceMasked: boolean): GateCellModel {
  let headline = cell.headline;
  if (cell.masked_sensitive && (cell.raw_value_krw !== null || cell.headline.includes(' / '))) {
    headline = `${formatKrw(cell.raw_value_krw, { masked: balanceMasked })} / ${formatKrw(cell.raw_limit_krw, { masked: balanceMasked })}`;
  }
  return {
    id: cell.id,
    title: cell.title,
    glyph: cell.glyph,
    headline,
    detail: cell.detail,
    maskedSensitive: cell.masked_sensitive,
    rawValueKrw: cell.raw_value_krw,
    rawLimitKrw: cell.raw_limit_krw,
    ratioPct: cell.ratio_pct,
  };
}

function applyControlCellOverlay(
  cells: GateCellModel[],
  patch: Partial<Pick<GateCellModel, 'glyph' | 'headline' | 'detail'>>,
): GateCellModel[] {
  return cells.map((cell) =>
    cell.id === 'control_transmission' ? { ...cell, ...patch } : cell,
  );
}

/**
 * Thin UI presentation adapter for backend-evaluated `GateModelDto`.
 * Applies ONLY client-local UI overlays:
 * 1) `balanceMasked` KRW formatting on `masked_sensitive` cells (`••••••` vs `₩...`),
 * 2) UI-local transport health (`authExpired`, `controlFreshness` staleness/error/revalidating).
 */
export function adaptGateModel(
  dto: GateModelDto | null | undefined,
  overlay: GatePresentationOverlay = {},
): GateModel {
  const {
    balanceMasked = true,
    authExpired = false,
    controlFreshness = null,
    send,
  } = overlay;

  let headline: GateHeadlineModel = dto
    ? {
        glyph: dto.headline.glyph,
        text: dto.headline.text,
        textWithGlyph:
          dto.headline.text_with_glyph || withGlyphPrefix(dto.headline.glyph, dto.headline.text),
        reasonCount: dto.headline.reason_count,
        reasons: [...dto.headline.reasons],
        rawReasons: [...dto.headline.raw_reasons],
        canEnter: dto.headline.can_enter,
      }
    : {
        glyph: 'unknown',
        text: '진입 가능 여부 확인 중 — 준비도 조회 대기',
        textWithGlyph: withGlyphPrefix('unknown', '진입 가능 여부 확인 중 — 준비도 조회 대기'),
        reasonCount: 0,
        reasons: [],
        rawReasons: [],
        canEnter: false,
      };

  let cells: GateCellModel[] = dto
    ? dto.cells.map((cell) => adaptGateCell(cell, balanceMasked))
    : makePlaceholderCells();

  const rawReasons = dto ? [...dto.raw_reasons] : [];

  const controlStale =
    controlFreshness?.kind === 'STALE' || controlFreshness?.isStale === true;
  const controlFailed = controlFreshness?.kind === 'FAILED';

  if (authExpired) {
    const text = '진입 가능 여부 확인 불가 — 인증 만료';
    headline = {
      ...headline,
      glyph: 'unknown',
      text,
      textWithGlyph: withGlyphPrefix('unknown', text),
      canEnter: false,
    };
    cells = applyControlCellOverlay(cells, {
      glyph: 'error',
      headline: '인증 만료',
      detail: '재연결 필요',
    });
  } else if (controlStale) {
    const text = '진입 가능 여부 확인 중 — 제어 상태 미갱신';
    headline = {
      ...headline,
      glyph: 'unknown',
      text,
      textWithGlyph: withGlyphPrefix('unknown', text),
      canEnter: false,
    };
    const controlCell = cells.find((c) => c.id === 'control_transmission');
    if (controlCell && controlCell.glyph !== 'estop') {
      cells = applyControlCellOverlay(cells, {
        glyph: 'unknown',
        headline: '제어 상태 미갱신',
        detail: controlCell.detail.includes('확인됨')
          ? controlCell.detail.replace('확인됨', '미갱신')
          : controlCell.detail,
      });
    }
  } else if (controlFailed) {
    const text = '진입 가능 여부 확인 불가 — 제어 상태 조회 실패';
    headline = {
      ...headline,
      glyph: 'unknown',
      text,
      textWithGlyph: withGlyphPrefix('unknown', text),
      canEnter: false,
    };
    cells = applyControlCellOverlay(cells, {
      glyph: 'error',
      headline: '제어 상태 조회 실패',
      detail: '로컬 서버 응답 확인 필요',
    });
  } else if (controlFreshness?.kind === 'LOADING' && !dto) {
    cells = applyControlCellOverlay(cells, {
      glyph: 'unknown',
      headline: '제어 상태 로딩',
    });
  } else if (controlFreshness?.kind === 'REVALIDATING' && dto) {
    const controlCell = cells.find((c) => c.id === 'control_transmission');
    if (controlCell) {
      cells = applyControlCellOverlay(cells, {
        detail: controlCell.detail.includes('확인됨')
          ? controlCell.detail.replace('확인됨', '재검증 중')
          : `${controlCell.detail} · 재검증 중`,
      });
    }
  }

  // The switch is unknown, disputed or being re-read: the cell says so instead of the server's
  // ON/OFF word, which was derived from one of the reads.
  if (!authExpired && (send === 'unknown' || send === 'disagree' || send === 'settling')) {
    const controlCell = cells.find((c) => c.id === 'control_transmission');
    if (controlCell && controlCell.glyph !== 'estop') {
      cells = applyControlCellOverlay(cells, {
        glyph: 'unknown',
        headline: send === 'settling' ? 'LIVE · 전송 확인 중' : 'LIVE · 전송 미확인',
        detail: send === 'settling' ? '전송 상태를 다시 읽는 중' : '전송 상태를 확인하지 못했거나 읽은 값이 서로 다름',
      });
    }
  }

  return {
    headline,
    cells,
    rawReasons,
  };
}
