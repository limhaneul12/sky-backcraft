import { describe, expect, it } from 'vitest';
import type { GateModelDto } from '@/lib/contracts';
import { adaptGateModel } from './readiness';

function makeGateModelDto(overrides: Partial<GateModelDto> = {}): GateModelDto {
  return {
    headline: {
      glyph: 'ok',
      text: '신규 진입 가능',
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

    // 2. Stale control poll -> ? 진입 가능 여부 확인 중 — 제어 상태 갱신 25초 전
    const staleGate = adaptGateModel(dto, {
      controlFreshness: {
        kind: 'STALE',
        label: '갱신 25초 전',
        glyph: 'unknown',
        isStale: true,
        ageMs: 25_000,
      },
    });
    expect(staleGate.headline.glyph).toBe('unknown');
    expect(staleGate.headline.canEnter).toBe(false);
    expect(staleGate.headline.textWithGlyph).toBe('? 진입 가능 여부 확인 중 — 제어 상태 갱신 25초 전');
    expect(staleGate.cells[0]).toMatchObject({
      glyph: 'unknown',
      headline: '제어 상태 갱신 25초 전',
      detail: '거래 제어 정상 · 갱신 25초 전',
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

    // 4b. An unknown or disputed switch replaces the server's ON/OFF word on the cell
    for (const [send, headline] of [
      ['unknown', 'LIVE · 전송 미확인'],
      ['disagree', 'LIVE · 전송 미확인'],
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
