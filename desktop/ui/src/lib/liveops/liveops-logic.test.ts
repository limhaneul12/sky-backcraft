import { describe, expect, it } from 'vitest';
import type {
  AutomationSessionView,
  GateModelDto,
  LiveRosterRowDto,
  RealtimeStatus,
  ResolvedConditionRowDto,
} from '@/lib/contracts';
import { cancelCellView } from './cancelCopy';
import { CONTROL_STALE_MS, classifyControl } from './controlFreshness';
import {
  labelOfBlockReason,
  labelOfOrderSide,
  labelOfOrderState,
  labelOfRole,
  labelOfSessionMode,
  labelOfSessionState,
} from './labels';
import { adaptGateModel } from './readiness';
import { adaptRoster, rosterDensity } from './roster';
import { adaptResolvedConditions } from './trace';

function makeSession(overrides: Partial<AutomationSessionView> = {}): AutomationSessionView {
  const now = '2026-12-07T10:00:00Z';
  return {
    session_id: 'sess-01',
    account_identity: 'acct-1',
    mode: 'LIVE',
    state: 'RUNNING',
    sequence: 1,
    policy_ref: {
      policy_id: 'pol-1',
      revision_id: 'rev-1',
      definition_digest: 'a'.repeat(64),
    },
    market: 'KRW-BTC',
    decision_interval: 'h1',
    risk: {
      max_order_notional_krw: '100000',
      max_daily_notional_krw: '500000',
      max_asset_exposure_krw: '300000',
      max_daily_loss_krw: '50000',
      max_open_orders: 2,
      max_orders_per_interval: 1,
      max_balance_age_seconds: 60,
      max_feed_age_seconds: 120,
    },
    created_at_utc: now,
    updated_at_utc: now,
    last_finalized_candle_at: now,
    last_balance_observed_at: now,
    unresolved_order_count: 0,
    fill_count: 0,
    recovery_reason: null,
    ...overrides,
  };
}

function makeGateModelDto(overrides: Partial<GateModelDto> = {}): GateModelDto {
  return {
    headline: {
      glyph: 'ok',
      text: '신규 진입 가능',
      text_with_glyph: '● 신규 진입 가능',
      reason_count: 0,
      reasons: [],
      raw_reasons: [],
      can_enter: true,
    },
    cells: [
      {
        id: 'control_transmission',
        title: '제어·전송',
        glyph: 'live',
        headline: 'LIVE · 전송 ON',
        detail: '거래 제어 정상 · 확인됨',
        masked_sensitive: false,
        raw_value_krw: null,
        raw_limit_krw: null,
        ratio_pct: null,
      },
      {
        id: 'realtime_market',
        title: '실시간 시세',
        glyph: 'ok',
        headline: '시세 정상',
        detail: '확정 봉 최신',
        masked_sensitive: false,
        raw_value_krw: null,
        raw_limit_krw: null,
        ratio_pct: null,
      },
      {
        id: 'order_reconciliation',
        title: '주문·대조',
        glyph: 'ok',
        headline: '주문 가능',
        detail: '미확정 주문 없음',
        masked_sensitive: false,
        raw_value_krw: null,
        raw_limit_krw: null,
        ratio_pct: null,
      },
      {
        id: 'daily_loss',
        title: '일일 손실',
        glyph: 'ok',
        headline: '₩5,000 / ₩50,000',
        detail: 'UTC 일자 기준선',
        masked_sensitive: true,
        raw_value_krw: '5000',
        raw_limit_krw: '50000',
        ratio_pct: 10,
      },
      {
        id: 'daily_notional_open_orders',
        title: '일일 주문·미체결',
        glyph: 'ok',
        headline: '₩100,000 / ₩500,000',
        detail: '미체결 0 / 2건',
        masked_sensitive: true,
        raw_value_krw: '100000',
        raw_limit_krw: '500000',
        ratio_pct: 20,
      },
      {
        id: 'entry_quota',
        title: '진입 한도',
        glyph: 'ok',
        headline: '1 / 3회',
        detail: '추가 진입 가능',
        masked_sensitive: false,
        raw_value_krw: null,
        raw_limit_krw: null,
        ratio_pct: 33.3,
      },
    ],
    raw_reasons: [],
    ...overrides,
  };
}

function makeRealtimeStatus(
  marketState: RealtimeStatus['market']['state'] = 'READY',
  privateState: RealtimeStatus['private']['state'] = 'READY',
): RealtimeStatus {
  const now = '2026-12-07T10:00:00Z';
  return {
    observed_at_utc: now,
    market: {
      state: marketState,
      connection_count: marketState === 'READY' ? 1 : 0,
      subscription_count: marketState === 'IDLE' ? 0 : 1,
      last_received_at_utc: now,
      last_reconciled_at_utc: now,
      reconnect_count: 0,
      dropped_messages: 0,
      ready_for_decisions: marketState === 'READY',
    },
    private: {
      state: privateState,
      connection_count: privateState === 'READY' ? 1 : 0,
      subscription_count: 1,
      last_received_at_utc: now,
      last_reconciled_at_utc: now,
      reconnect_count: 0,
      dropped_messages: 0,
      ready_for_decisions: privateState === 'READY',
    },
  };
}

describe('trace.ts — thin ResolvedConditionRowDto presentation adapter', () => {
  it('adapts backend-resolved Tier 1, short-circuited null-evidence, and Tier 2 rows cleanly', () => {
    const dtos: ResolvedConditionRowDto[] = [
      {
        ast_path: 'builtin:entry:rsi_lt_entry_threshold',
        tier: 1,
        role: 'ENTRY',
        role_label: '진입',
        display_name: 'RSI 눌림목 진입 (RSI(14) < 68)',
        expression: 'RSI(14) < 68',
        outcome: {
          status: 'FALSE',
          reason: null,
          label: '미충족',
          detail_label: '미충족',
          tone: 'err',
          is_short_circuited: false,
        },
        evidence: {
          text: '71.2 ≮ 68.0',
          sr_text: '71.2, 68.0 미만 아님',
          kind_label: '값 비교',
        },
        raw_trace: {
          scope: { kind: 'BUILTIN_STRATEGY', strategy: 'S3' },
          ast_path: 'builtin:entry:rsi_lt_entry_threshold',
          role: 'ENTRY',
          outcome: { status: 'FALSE' },
          evidence: { kind: 'COMPARISON', left: 71.2, comparison: 'LT', right: 68 },
        },
      },
      {
        ast_path: 'rule:r1:when:and:1',
        tier: 1,
        role: 'FILTER',
        role_label: '필터',
        display_name: '현금 보유 상태',
        expression: '보유 상태 = 현금',
        outcome: {
          status: 'NOT_EVALUATED',
          reason: 'AND_SHORT_CIRCUIT',
          label: '평가 안 함',
          detail_label: '평가 안 함 (앞 조건에서 결정)',
          tone: 'muted',
          is_short_circuited: true,
        },
        evidence: null,
        raw_trace: {
          scope: { kind: 'RULE_CONDITION', rule_id: 'r1' },
          ast_path: 'rule:r1:when:and:1',
          role: 'FILTER',
          outcome: { status: 'NOT_EVALUATED', reason: 'AND_SHORT_CIRCUIT' },
          evidence: null,
        },
      },
      {
        ast_path: 'rule:unknown:0',
        tier: 2,
        role: 'ENTRY',
        role_label: '진입',
        display_name: '진입 1 · 값 비교',
        expression: '',
        outcome: {
          status: 'TRUE',
          reason: null,
          label: '충족',
          detail_label: '충족',
          tone: 'ok',
          is_short_circuited: false,
        },
        evidence: {
          text: '10 > 5',
          sr_text: '10, 5 초과',
          kind_label: '값 비교',
        },
        raw_trace: {
          scope: { kind: 'RULE_CONDITION', rule_id: 'unknown' },
          ast_path: 'rule:unknown:0',
          role: 'ENTRY',
          outcome: { status: 'TRUE' },
          evidence: { kind: 'COMPARISON', left: 10, comparison: 'GT', right: 5 },
        },
      },
    ];

    const adapted = adaptResolvedConditions(dtos);
    expect(adapted).toHaveLength(3);

    expect(adapted[0]).toMatchObject({
      astPath: 'builtin:entry:rsi_lt_entry_threshold',
      tier: 1,
      role: 'ENTRY',
      roleLabel: '진입',
      displayName: 'RSI 눌림목 진입 (RSI(14) < 68)',
      expression: 'RSI(14) < 68',
      outcome: {
        status: 'FALSE',
        detailLabel: '미충족',
        tone: 'err',
        isShortCircuited: false,
      },
      evidence: {
        text: '71.2 ≮ 68.0',
        srText: '71.2, 68.0 미만 아님',
        kindLabel: '값 비교',
      },
    });

    expect(adapted[1]!.evidence).toEqual({
      text: '—',
      srText: '평가 안 함, 앞 조건에서 결정',
      kindLabel: '근거 없음',
    });

    expect(adapted[2]!.tier).toBe(2);
    expect(adapted[2]!.expression).toBeNull();
    expect(adaptResolvedConditions(null)).toEqual([]);
  });
});

describe('readiness.ts — thin GateModelDto presentation adapter (privacy masking & transport overlays)', () => {
  it('applies balanceMasked KRW formatting ONLY to masked_sensitive cells while preserving non-numeric labels', () => {
    const dto = makeGateModelDto();

    // Masked (default ON)
    const masked = adaptGateModel(dto, { balanceMasked: true });
    expect(masked.headline.glyph).toBe('ok');
    expect(masked.headline.textWithGlyph).toBe('● 신규 진입 가능');
    expect(masked.cells).toHaveLength(6);
    expect(masked.cells[3]!.headline).toBe('•••••• / ••••••');
    expect(masked.cells[4]!.headline).toBe('•••••• / ••••••');
    expect(masked.cells[5]!.headline).toBe('1 / 3회');

    // Unmasked (explicit OFF)
    const unmasked = adaptGateModel(dto, { balanceMasked: false });
    expect(unmasked.cells[3]!.headline).toBe('₩5,000 / ₩50,000');
    expect(unmasked.cells[4]!.headline).toBe('₩100,000 / ₩500,000');

    // Missing baseline label ('기준선 미확보') must NOT be overwritten when raw_value_krw is null
    const unavailableLossDto = makeGateModelDto({
      cells: makeGateModelDto().cells.map((c) =>
        c.id === 'daily_loss'
          ? {
              ...c,
              glyph: 'unknown',
              headline: '기준선 미확보',
              raw_value_krw: null,
              raw_limit_krw: '50000',
            }
          : c,
      ),
    });
    const unavailableGate = adaptGateModel(unavailableLossDto, { balanceMasked: true });
    expect(unavailableGate.cells[3]!.headline).toBe('기준선 미확보');
  });

  it('applies UI-local transport health overlays (authExpired, STALE, FAILED, REVALIDATING) and handles null DTO', () => {
    const dto = makeGateModelDto();

    // 1. Auth expired -> ? 진입 가능 여부 확인 불가 — 인증 만료
    const authGate = adaptGateModel(dto, { authExpired: true });
    expect(authGate.headline.glyph).toBe('unknown');
    expect(authGate.headline.canEnter).toBe(false);
    expect(authGate.headline.textWithGlyph).toBe('? 진입 가능 여부 확인 불가 — 인증 만료');
    expect(authGate.cells[0]).toMatchObject({
      glyph: 'error',
      headline: '인증 만료',
      detail: '재연결 필요',
    });

    // 2. Stale control poll -> ? 진입 가능 여부 확인 중 — 제어 상태 미갱신
    const staleGate = adaptGateModel(dto, {
      controlFreshness: {
        kind: 'STALE',
        label: '미갱신',
        glyph: 'unknown',
        isStale: true,
        ageMs: 25_000,
      },
    });
    expect(staleGate.headline.glyph).toBe('unknown');
    expect(staleGate.headline.canEnter).toBe(false);
    expect(staleGate.headline.textWithGlyph).toBe('? 진입 가능 여부 확인 중 — 제어 상태 미갱신');
    expect(staleGate.cells[0]).toMatchObject({
      glyph: 'unknown',
      headline: '제어 상태 미갱신',
      detail: '거래 제어 정상 · 미갱신',
    });

    // 3. Failed control poll -> ? 진입 가능 여부 확인 불가 — 제어 상태 조회 실패
    const failedGate = adaptGateModel(dto, {
      controlFreshness: {
        kind: 'FAILED',
        label: '실패',
        glyph: 'error',
        isStale: false,
        ageMs: null,
      },
    });
    expect(failedGate.headline.glyph).toBe('unknown');
    expect(failedGate.headline.canEnter).toBe(false);
    expect(failedGate.headline.textWithGlyph).toBe(
      '? 진입 가능 여부 확인 불가 — 제어 상태 조회 실패',
    );
    expect(failedGate.cells[0]).toMatchObject({
      glyph: 'error',
      headline: '제어 상태 조회 실패',
    });

    // 4. Revalidating keeps backend headline intact and updates cell 0 freshness wording only
    const revalGate = adaptGateModel(dto, {
      controlFreshness: {
        kind: 'REVALIDATING',
        label: '재검증 중',
        glyph: 'ok',
        isStale: false,
        ageMs: 4_000,
      },
    });
    expect(revalGate.headline.canEnter).toBe(true);
    expect(revalGate.headline.textWithGlyph).toBe('● 신규 진입 가능');
    expect(revalGate.cells[0]!.detail).toBe('거래 제어 정상 · 재검증 중');

    // 4b. An unknown, disputed or re-read switch replaces the server's ON/OFF word on the cell
    for (const [send, headline] of [
      ['unknown', 'LIVE · 전송 미확인'],
      ['disagree', 'LIVE · 전송 미확인'],
      ['settling', 'LIVE · 전송 확인 중'],
    ] as const) {
      const cell = adaptGateModel(dto, { send }).cells[0]!;
      expect(cell.headline).toBe(headline);
      expect(cell.glyph).toBe('unknown');
    }
    expect(adaptGateModel(dto, { send: 'on' }).cells[0]!.headline).toBe('LIVE · 전송 ON');
    expect(adaptGateModel(dto, { send: 'off' }).cells[0]!.headline).toBe('LIVE · 전송 ON');

    // 5. Null DTO placeholder before first server response
    const placeholder = adaptGateModel(null, {
      controlFreshness: {
        kind: 'LOADING',
        label: '로딩',
        glyph: 'unknown',
        isStale: false,
        ageMs: null,
      },
    });
    expect(placeholder.cells).toHaveLength(6);
    expect(placeholder.headline.glyph).toBe('unknown');
    expect(placeholder.cells[0]!.headline).toBe('제어 상태 로딩');
  });
});

describe('roster.ts — thin LiveRosterRowDto adapter & CSS density thresholds (6/7/13/14)', () => {
  it('preserves backend anomaly-first roster order and status view models without re-sorting', () => {
    const dtos: LiveRosterRowDto[] = [
      {
        session: makeSession({ session_id: 's-recon', state: 'NEEDS_RECONCILIATION' }),
        strategy_name: 'S3 RSI 눌림목',
        sort_rank: 0,
        status_view: {
          glyph: 'error',
          state_label: '대조 필요 · 종료만 가능',
          mode_glyph: null,
          mode_label: 'LIVE · 전송 OFF',
          combined_label: 'LIVE · 전송 OFF · 대조 필요 · 종료만 가능',
          stop_only: true,
          has_row_warning: false,
          has_error: true,
        },
      },
      {
        session: makeSession({ session_id: 's-running', state: 'RUNNING' }),
        strategy_name: 'Momentum Breakout Rules',
        sort_rank: 2,
        status_view: {
          glyph: 'ok',
          state_label: '실행 중',
          mode_glyph: 'live',
          mode_label: 'LIVE · 전송 ON',
          combined_label: 'LIVE · 전송 ON · 실행 중',
          stop_only: false,
          has_row_warning: false,
          has_error: false,
        },
      },
      {
        session: makeSession({ session_id: 's-stopped', state: 'STOPPED' }),
        strategy_name: 'S1 추세 돌파',
        sort_rank: 4,
        status_view: {
          glyph: null,
          state_label: '종료됨',
          mode_glyph: null,
          mode_label: 'LIVE · 전송 OFF',
          combined_label: 'LIVE · 전송 OFF · 종료됨',
          stop_only: false,
          has_row_warning: false,
          has_error: false,
        },
      },
    ];

    const adapted = adaptRoster(dtos);
    expect(adapted.map((r) => r.session.session_id)).toEqual(['s-recon', 's-running', 's-stopped']);
    expect(adapted[0]).toMatchObject({
      strategyName: 'S3 RSI 눌림목',
      sortRank: 0,
      statusView: {
        glyph: 'error',
        stateLabel: '대조 필요 · 종료만 가능',
        modeLabel: 'LIVE · 전송 OFF',
        stopOnly: true,
        hasError: true,
      },
    });
    expect(adapted[1]!.statusView).toMatchObject({
      modeGlyph: 'live',
      modeLabel: 'LIVE · 전송 ON',
    });
    expect(adapted[2]!.statusView.glyph).toBeNull();
    expect(adapted[2]!.statusView.stateLabel).toBe('종료됨');
    expect(adaptRoster(null)).toEqual([]);
  });

  it('enforces exact density thresholds at 6, 7, 13, and 14 sessions', () => {
    expect(rosterDensity(6)).toEqual({ density: 'comfortable', lines: 2, rowHeightPx: 52 });
    expect(rosterDensity(7)).toEqual({ density: 'standard', lines: 2, rowHeightPx: 44 });
    expect(rosterDensity(13)).toEqual({ density: 'standard', lines: 2, rowHeightPx: 44 });
    expect(rosterDensity(14)).toEqual({ density: 'compact', lines: 1, rowHeightPx: 32 });
  });
});

describe('controlFreshness.ts — 5 categories & 20s stale boundary without promotion during window-focus revalidation', () => {
  it('uses CONTROL_STALE_MS = 20_000 and does not promote to 미갱신 while revalidating on window focus', () => {
    expect(CONTROL_STALE_MS).toBe(20_000);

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

    // 20,001ms idle -> 미갱신
    expect(
      classifyControl({
        isLoading: false,
        isError: false,
        isFetching: false,
        hasData: true,
        observedAtMs: 79_999,
        nowMs: 100_000,
      }),
    ).toMatchObject({ kind: 'STALE', label: '미갱신', isStale: true });

    // 45,000ms age during window-focus revalidation -> stays 재검증 중 (isStale: false!)
    expect(
      classifyControl({
        isLoading: false,
        isError: false,
        isFetching: false,
        hasData: true,
        observedAtMs: 55_000,
        nowMs: 100_000,
        isWindowFocusRevalidating: true,
      }),
    ).toMatchObject({ kind: 'REVALIDATING', label: '재검증 중', isStale: false });
  });
});

describe('cancelCopy.ts & labels.ts — strict capabilities.can_cancel_order gate & 2-branch LIVE copy', () => {
  it('exposes cancel button ONLY when capabilities.can_cancel_order is true and branches LIVE copy on private.state === READY', () => {
    expect(
      cancelCellView({
        mode: 'MOCK',
        orderState: 'RESERVED',
        capabilities: { can_cancel_order: false },
      }).showCancelButton,
    ).toBe(false);

    expect(
      cancelCellView({
        mode: 'MOCK',
        orderState: 'OPEN',
        capabilities: { can_cancel_order: true },
      }),
    ).toMatchObject({ showCancelButton: true, buttonLabel: '주문 취소' });

    // Branch 1: LIVE + private READY
    expect(
      cancelCellView({
        mode: 'LIVE',
        orderState: 'OPEN',
        capabilities: { can_cancel_order: false },
        realtimeStatus: makeRealtimeStatus('READY', 'READY'),
      }),
    ).toEqual({
      showCancelButton: false,
      buttonLabel: '주문 취소',
      primaryCopy: '앱에서 취소 불가',
      secondaryCopy: '업비트에서 취소하면 자동 반영',
    });

    // Branch 2: LIVE + private NOT READY (e.g. RECOVERING / ERROR / null)
    expect(
      cancelCellView({
        mode: 'LIVE',
        orderState: 'OPEN',
        capabilities: { can_cancel_order: false },
        realtimeStatus: makeRealtimeStatus('READY', 'RECOVERING'),
      }),
    ).toEqual({
      showCancelButton: false,
      buttonLabel: '주문 취소',
      primaryCopy: '앱에서 취소 불가',
      secondaryCopy: '업비트 앱에서 확인 (연결 복구 시 자동 반영)',
    });

    // Korean enum tables
    expect(labelOfSessionState('NEEDS_RECONCILIATION')).toBe('대조 필요');
    expect(labelOfSessionMode('LIVE', false)).toBe('LIVE · 전송 OFF');
    expect(labelOfSessionMode('LIVE', true)).toBe('LIVE · 전송 ON');
    expect(labelOfOrderState('SUBMITTED_UNKNOWN')).toBe('전송 미확정');
    // A filled market buy is reported as cancelled by the venue.
    expect(labelOfOrderState('CANCELLED', '0.00027015')).toBe('체결 · 잔량 취소');
    expect(labelOfOrderState('CANCELLED', '0.00000000')).toBe('취소됨');
    expect(labelOfOrderSide('BID')).toBe('매수');
    expect(labelOfOrderSide('ASK')).toBe('매도');
    expect(labelOfRole('ENTRY_QUOTA')).toBe('진입 한도');
    expect(labelOfBlockReason('EMERGENCY_STOP_LATCHED')).toBe('긴급 정지 걸림');
  });
});
