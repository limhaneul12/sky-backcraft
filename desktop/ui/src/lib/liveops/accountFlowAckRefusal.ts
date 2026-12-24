import { EMERGENCY_CLEAR_FACT, remedy, renderRemedy, type Remedy } from './remedy';

/** The server's refusal of an acknowledgement, sorted into what the screen may honestly say. */

export interface AckRefusal {
  /** Raw code, shown secondary and copyable; null when the server named none. */
  code: string | null;
  text: string;
  /** The typed step behind `text`; `remedies.test.ts` pins its kind per code. */
  remedy: Remedy;
  /** The endpoint's own message, shown only while the amounts are visible (it may echo a value). */
  detail?: string;
  /** Reading the account again and reopening can fix it. */
  refreshable: boolean;
  /**
   * `none_changed`: a pre-commit refusal this build recognises, so nothing was recorded.
   * `unconfirmed`: the server answered with an error this build cannot place; it may or may not
   * have been applied, so the screen must not claim either.
   * `not_sent`: this app stopped the request itself before sending, so the server never saw it.
   */
  certainty: 'none_changed' | 'unconfirmed' | 'not_sent';
}

const REFUSALS: ReadonlyArray<{ code: string; remedy: Remedy; refreshable: boolean; showsServerMessage?: boolean }> = [
  {
    code: 'ACCOUNT_FLOW_DELTA_MISMATCH',
    remedy: remedy(
      'refresh',
      '서버가 방금 계좌를 다시 읽었더니 입출금 차이가 화면의 금액과 다릅니다. 화면의 금액은 그보다 먼저 읽은 값입니다',
    ),
    refreshable: true,
  },
  {
    code: 'NO_KRW_DIFFERENCE',
    remedy: remedy('none', '서버가 다시 읽었더니 장부와 이미 일치합니다. 인정할 입출금이 없습니다'),
    refreshable: true,
  },
  {
    code: 'NON_KRW_CURRENCY_DIFFERS',
    remedy: remedy(
      'refresh',
      '원화 외 자산(코인)의 수량 차이가 요청에 담기지 않아 인정할 수 없습니다. 화면이 서버와 맞지 않으니 새로 불러온 뒤 다시 여십시오',
    ),
    refreshable: true,
  },
  {
    // The server's message names the sessions and the shortfall; it is shown as detail.
    code: 'NON_KRW_POSITION_SHORTFALL',
    remedy: remedy(
      'operator:release-position',
      '거래소에 있는 코인이 세션들이 장부에 가진 포지션보다 적어 인정할 수 없습니다',
    ),
    refreshable: true,
    showsServerMessage: true,
  },
  {
    code: 'ASSET_MARK_UNAVAILABLE',
    remedy: remedy(
      'refresh',
      '이 코인의 확정 시세가 아직 없어 원화로 평가할 수 없습니다. 다음 확정 봉이 들어온 뒤 다시 읽으면 인정할 수 있습니다',
    ),
    refreshable: true,
  },
  {
    code: 'OPEN_OR_RESERVED_ORDERS',
    remedy: remedy('wait-server', '미체결·예약된 주문이 있어 인정할 수 없습니다. 주문이 모두 끝난 뒤 다시 시도할 수 있습니다'),
    refreshable: true,
  },
  {
    code: 'EMERGENCY_LATCHED',
    remedy: remedy(
      'exchange-manual',
      `긴급 정지가 걸려 있어 인정할 수 없습니다. ${EMERGENCY_CLEAR_FACT}`,
    ),
    refreshable: false,
  },
  {
    // Every emitter of this code checks the process-level execution policy fixed when the server
    // started (`LiveExecutionPolicy`), not the runtime send switch, which has its own code.
    code: 'LIVE_TRADING_DISABLED',
    remedy: remedy(
      'operator:server-setting',
      '이 서버 프로세스에서는 실주문 실행이 허용되어 있지 않아 서버가 인정을 받지 않았습니다. 상단의 실주문 전송 스위치로는 바뀌지 않습니다',
    ),
    refreshable: false,
  },
  {
    // The reference is captured by a LIVE account read made while the server's policy allows live
    // execution, so it is not a dead end.
    code: 'LIVE_ACTIVATION_REFERENCE_MISSING',
    remedy: remedy(
      'wait-server',
      '조정할 활성화 기준 평가액이 아직 없습니다. 서버가 실주문 실행을 허용하는 상태에서 LIVE 계좌를 읽으면 기록됩니다',
    ),
    refreshable: false,
  },
  {
    code: 'LIVE_ACTIVATION_REFERENCE_MARKS_PENDING',
    remedy: remedy('wait-server', '활성화 기준 평가액이 아직 검증되지 않았습니다. 시세 평가가 끝난 뒤 다시 시도할 수 있습니다'),
    refreshable: true,
  },
];

/** The refusal codes this build recognises, for the structural table in `remedies.test.ts`. */
export const ACK_REFUSAL_REMEDIES: ReadonlyArray<{ code: string; remedy: Remedy }> = REFUSALS.map(
  ({ code, remedy: step }) => ({ code, remedy: step }),
);

export type AckFailure =
  | { kind: 'refused'; refusal: AckRefusal }
  /** The write may or may not have been applied: only a retry with the same request id settles it. */
  | { kind: 'unknown'; message: string; code: string | null };

export function readErrorCode(payload: unknown): string | null {
  if (typeof payload !== 'object' || payload === null) return null;
  const code = (payload as { error_code?: unknown }).error_code;
  return typeof code === 'string' && code !== '' ? code : null;
}

const UNKNOWN_TEXT = '요청 결과를 확인하지 못했습니다. 서버가 받았을 수 있습니다.';

/**
 * Sorts a failed call into what the screen may honestly say. Only a refusal this build
 * recognises (a documented pre-commit code) is reported as "nothing changed". The server's own
 * `OUTCOME_UNKNOWN` and every transport failure are an unknown outcome. Any other server error
 * is shown with its raw code and no claim either way. The backend's free-text fix hint is never
 * read or shown: it embeds the backend message, which can carry amounts.
 */
export function classifyAckFailure(error: unknown): AckFailure {
  const unknown = (message: string, code: string | null = null): AckFailure => ({ kind: 'unknown', message, code });
  if (!(error instanceof Error)) return unknown(UNKNOWN_TEXT);
  const payload = (error as { payload?: unknown }).payload;
  const status = (error as { httpStatus?: number }).httpStatus;
  const rawCode = (error as { code?: unknown }).code;
  const errorCode = readErrorCode(payload);
  if (typeof status === 'number') return unknown(UNKNOWN_TEXT);
  let haystack = error.message;
  if (payload !== undefined) {
    try {
      haystack += ` ${typeof payload === 'string' ? payload : JSON.stringify(payload)}`;
    } catch {
      /* unreadable payload: the message alone is searched */
    }
  }
  if (errorCode === 'OUTCOME_UNKNOWN' || haystack.includes('OUTCOME_UNKNOWN')) {
    return unknown('서버가 결과를 알 수 없다고 답했습니다. 인정이 반영되었을 수도, 아닐 수도 있습니다.', 'OUTCOME_UNKNOWN');
  }
  const refused = (refusal: Omit<AckRefusal, 'certainty' | 'text' | 'remedy'> & { step: Remedy }): AckFailure => {
    const { step, ...rest } = refusal;
    return {
      kind: 'refused',
      refusal: { ...rest, remedy: step, text: renderRemedy(step) ?? '', certainty: 'none_changed' },
    };
  };
  // JSON-RPC invalid params: refused by the endpoint before any tool ran, and a retry fails alike.
  if (String(rawCode) === '-32602') {
    return refused({
      code: '-32602',
      step: remedy('none', '서버가 요청 형식을 받아들이지 않았습니다. 이 앱과 서버 버전이 맞지 않을 수 있습니다'),
      detail: error.message,
      refreshable: false,
    });
  }
  for (const entry of REFUSALS) {
    if (errorCode === entry.code || haystack.includes(entry.code)) {
      return refused({
        code: entry.code,
        step: entry.remedy,
        refreshable: entry.refreshable,
        ...(entry.showsServerMessage ? { detail: error.message } : {}),
      });
    }
  }
  if (/sequence conflict/i.test(haystack)) {
    return refused({
      code: 'SEQUENCE_CONFLICT',
      step: remedy('refresh', '그 사이 세션이 바뀌었습니다'),
      refreshable: true,
    });
  }
  if (/cannot acknowledge an account flow from/i.test(haystack)) {
    return refused({
      code: 'SESSION_STATE_NOT_ELIGIBLE',
      step: remedy('none', '이 세션 상태에서는 입출금을 인정할 수 없습니다 (실행 중·일시정지·대조 필요 상태의 세션, 또는 이 계좌에 그런 세션이 없을 때의 종료된 세션만 가능합니다)'),
      refreshable: true,
    });
  }
  if (/previously rejected/i.test(haystack)) {
    return refused({
      code: 'REQUEST_PREVIOUSLY_REJECTED',
      step: remedy('none', '같은 요청 번호가 이미 거절되었습니다. 창을 닫고 새로 여십시오'),
      refreshable: true,
    });
  }
  if (rawCode === 'TOOL_ERROR') {
    const step = remedy('none', '이 앱이 알지 못하는 사유입니다. 세션 상태와 계좌를 직접 확인한 뒤 새로 여십시오');
    return {
      kind: 'refused',
      refusal: {
        code: errorCode,
        text: renderRemedy(step) ?? '',
        remedy: step,
        refreshable: true,
        certainty: 'unconfirmed',
      },
    };
  }
  return unknown(UNKNOWN_TEXT);
}
