import type {
  AutomationBaselineSource,
  AutomationBaselineVerificationState,
  AutomationDailyDebrief,
  AutomationFreshness,
  AutomationLossReferenceBasis,
  AutomationOrderState,
  AutomationSessionMode,
  AutomationSessionState,
  AutomationSide,
  EntryBlockCategory,
  PolicyConditionEvidence,
  PolicyConditionOutcome,
  PolicyConditionReason,
  PolicyConditionRole,
  PositionState,
  RealtimeConnectionState,
  TradingControlState,
} from '@/lib/contracts';

/**
 * Shared 7-shape operational vocabulary across domain models and StatusGlyph.
 * - ok: ● 정상
 * - off: ○ 꺼짐·일시정지·대기
 * - warn: ▲ 경고 (행 단위 이상)
 * - error: ◆ 오류 (대조 필요·장애·끊김·인증 만료)
 * - estop: ■ 긴급 정지
 * - live: ▶ 실주문 전송 켜짐
 * - unknown: ? 확인 불가·미갱신
 */
export type LiveOpsGlyph = 'ok' | 'off' | 'warn' | 'error' | 'estop' | 'live' | 'unknown';
export type StatusGlyphKind = LiveOpsGlyph;

export function labelOfSessionState(state: AutomationSessionState | string): string {
  switch (state) {
    case 'RUNNING':
      return '실행 중';
    case 'PAUSED':
      return '일시정지';
    case 'STOPPED':
      return '종료됨';
    case 'NEEDS_RECONCILIATION':
      return '대조 필요';
    case 'BLOCKED_APPROVAL':
      return '승인 대기';
    case 'FAULTED':
      return '장애';
    default:
      return '상태 미상';
  }
}

/**
 * Product invariant: LIVE must never appear alone — always paired with send gate state.
 * `null`/`undefined` means the switch has no current read and is worded as unknown, never as OFF.
 */
export function labelOfSessionMode(
  mode: AutomationSessionMode,
  liveSendEnabled?: boolean | null,
): string {
  if (mode === 'MOCK') {
    return 'MOCK';
  }
  if (liveSendEnabled === true) {
    return 'LIVE · 전송 ON';
  }
  if (liveSendEnabled === false) {
    return 'LIVE · 전송 OFF';
  }
  // No current read: the switch is unknown, which is not the same as off.
  return 'LIVE · 전송 미확인';
}

export function labelOfOrderState(state: AutomationOrderState | string, executedVolume?: string | null): string {
  // A filled market buy comes back from the venue as `cancel`: only the unspent remainder was cancelled.
  if ((state === 'CANCELLED' || state === 'cancel') && /[1-9]/.test(executedVolume ?? '')) return '체결 · 잔량 취소';
  switch (state) {
    case 'RESERVED':
      return '예약됨';
    case 'SUBMITTED_UNKNOWN':
      return '전송 미확정';
    case 'OPEN':
      return '미체결';
    case 'PARTIALLY_FILLED':
      return '부분 체결';
    case 'FILLED':
    case 'done':
      return '체결 완료';
    case 'CANCELLED':
    case 'cancel':
      return '취소됨';
    case 'REJECTED':
      return '거부됨';
    case 'NEEDS_RECONCILIATION':
      return '대조 필요';
    case 'wait':
      return '미체결 대기';
    case 'watch':
      return '예약 감시';
    default:
      return '기타 상태';
  }
}

export function labelOfOrderSide(side: AutomationSide | string): string {
  switch (side.toUpperCase()) {
    case 'BID':
    case 'BUY':
      return '매수';
    case 'ASK':
    case 'SELL':
      return '매도';
    default:
      return '방향 미상';
  }
}

export function labelOfPositionState(state: PositionState | string): string {
  switch (state) {
    case 'CASH':
      return '현금';
    case 'LONG':
      return '보유';
    default:
      return '미상';
  }
}

export function labelOfOutcomeStatus(status: PolicyConditionOutcome['status'] | string): string {
  switch (status) {
    case 'TRUE':
      return '충족';
    case 'FALSE':
      return '미충족';
    case 'NOT_EVALUATED':
      return '평가 안 함';
    case 'NOT_CAPTURED':
      return '기록 없음';
    case 'UNKNOWN':
      return '확인 불가';
    default:
      return '확인 불가';
  }
}

export function labelOfConditionReason(reason: PolicyConditionReason | string): string {
  switch (reason) {
    case 'AND_SHORT_CIRCUIT':
    case 'OR_SHORT_CIRCUIT':
      return '앞 조건에서 결정';
    case 'IF_BRANCH_NOT_SELECTED':
      return '선택되지 않은 분기';
    case 'PRIOR_RULE_MATCHED':
      return '선행 규칙 충족';
    case 'RULE_NOT_MATCHED':
      return '규칙 미일치';
    case 'CROSS_HISTORY_UNAVAILABLE':
      return '이전 교차 이력 부족';
    case 'TRACE_NOT_CAPTURED':
      return '조건 기록 미수집';
    case 'RISK_LIMIT_BLOCKED':
      return '위험 한도 차단';
    default:
      return `알 수 없는 사유 (${reason})`;
  }
}

export function labelOfEvidenceKind(kind: PolicyConditionEvidence['kind'] | string): string {
  switch (kind) {
    case 'COMPARISON':
      return '값 비교';
    case 'CROSSING':
      return '교차 비교';
    case 'POSITION':
      return '보유 상태 비교';
    case 'COUNT_COMPARISON':
      return '횟수 비교';
    case 'WEIGHT_BAND':
      return '비중 편차 비교';
    case 'WEIGHT_COMPARISON':
      return '비중 비교';
    default:
      return '조건 비교';
  }
}

export function labelOfRole(role: PolicyConditionRole | string): string {
  switch (role) {
    case 'ENTRY':
      return '진입';
    case 'ENTRY_QUOTA':
      return '진입 한도';
    case 'FILTER':
      return '필터';
    case 'EXIT':
      return '청산';
    case 'CLASSIFICATION':
      return '분류';
    case 'UNSPECIFIED':
    default:
      return '조건';
  }
}

export const labelOfConditionRole = labelOfRole;

export function labelOfDecisionAction(action: string): string {
  switch (action) {
    case 'BUY':
      return '매수';
    case 'SELL':
      return '매도';
    case 'HOLD':
      return '유지';
    case 'NOT_EVALUATED':
      return '평가 안 함';
    case 'NOT_CAPTURED':
      return '기록 없음';
    default:
      return '확인 불가';
  }
}

export function labelOfExecutionState(state: string): string {
  switch (state) {
    case 'NOT_EVALUATED':
      return '평가 안 함';
    case 'NO_ORDER':
      return '주문 없음';
    case 'REJECTED':
      return '주문 거부';
    case 'PENDING':
      return '체결 대기';
    case 'FILLED':
      return '체결 완료';
    case 'PARTIALLY_FILLED':
      return '부분 체결';
    case 'CANCELLED':
      return '주문 취소';
    case 'EXPIRED':
      return '신호 만료';
    case 'NOT_CAPTURED':
      return '기록 없음';
    default:
      return '상태 미상';
  }
}

export function labelOfConditionTraceCapture(capture: string | null | undefined): string {
  switch (capture) {
    case 'CAPTURED':
      return '전체 기록됨';
    case 'PARTIAL_CAPTURE':
      return '일부 기록됨';
    case 'NOT_CAPTURED':
      return '기록 없음';
    default:
      return '확인 불가';
  }
}

/** The Korean label of a backend block code, or `null` when this build does not know the code. */
export function knownBlockCodeLabel(code: string): string | null {
  if (code.startsWith('FINALIZED_FEED_NOT_FRESH') || code === 'LIVE_ACTIVATION_FEED_NOT_FRESH') {
    return '확정 시세 지연';
  }
  if (code.startsWith('BALANCE_SNAPSHOT_NOT_FRESH')) {
    return '잔고 스냅샷 지연';
  }
  if (code.startsWith('RECOVERY:')) {
    return '세션 복구 필요';
  }
  switch (code) {
    case 'EXECUTION_NOT_RUNNING':
    case 'SESSION_NOT_RUNNING':
      return '세션 미실행';
    case 'TRADING_CONTROL_PAUSED':
    case 'ORDER_ADMISSION_BLOCKED':
      return '거래 제어 일시정지';
    case 'EMERGENCY_STOP_LATCHED':
      return '긴급 정지 걸림';
    case 'TRANSMISSION_BLOCKED':
      return '실주문 전송 꺼짐';
    case 'LIVE_TRADING_DISABLED':
      // The process-level execution policy fixed when the server started, not the runtime send
      // switch (which is LIVE_ORDER_SENDING_DISABLED / TRANSMISSION_BLOCKED).
      return '이 서버에서 실주문 실행 불허 (서버 시작 설정)';
    case 'LIVE_GRANT_INACTIVE':
      return '실주문 권한 비활성';
    case 'MARKET_CONDITION_UNMET':
      return '시장 진입 조건 미충족';
    case 'ENTRY_EVIDENCE_UNAVAILABLE':
      return '진입 판단 근거 미확보';
    case 'NO_RECORDED_ENTRY_REQUEST':
      return '최근 매수 요청 없음';
    case 'RECONCILIATION_REQUIRED':
    case 'UNRESOLVED_VENUE_ORDER_READBACK_REQUIRED':
      return '미확정 주문 대조 필요';
    case 'DAILY_NOTIONAL_LIMIT_REACHED':
      return '일일 주문 한도 도달';
    case 'ASSET_EXPOSURE_LIMIT_REACHED':
      return '자산 노출 한도 도달';
    case 'LOSS_LIMIT_REACHED':
      return '일일 손실 한도 도달';
    case 'LOSS_REFERENCE_UNAVAILABLE':
      return '손실 기준선 미확보';
    case 'OPEN_ORDER_LIMIT_REACHED':
      return '미체결 건수 한도 도달';
    case 'INTERVAL_ORDER_LIMIT_REACHED':
      return '봉당 주문 횟수 한도 도달';
    case 'ASSET_EXPOSURE_UNKNOWN':
      return '자산 노출 산출 불가';
    case 'DATA_NOT_READY':
      return '시세 미준비';
    case 'PRIVATE_ACCOUNT_RECOVERY_REQUIRED':
      return '계좌 상태 복구 필요';
    case 'EFFECT_AUTHORIZATION_BLOCKED':
      return '실행 권한 차단';
    default:
      return null;
  }
}

/** An unknown code is shown as itself, never as a generic \"other reason\". */
function labelOfRawBlockCode(code: string): string {
  return knownBlockCodeLabel(code) ?? `알 수 없는 사유 (${code})`;
}

export function labelOfBlockReason(reason: EntryBlockCategory | string): string {
  if (typeof reason === 'string') {
    return labelOfRawBlockCode(reason);
  }
  if ('POLICY_ENTRY_LIMIT_EXHAUSTED' in reason) {
    const { used, limit } = reason.POLICY_ENTRY_LIMIT_EXHAUSTED;
    return `진입 한도 소진 (${used}/${limit})`;
  }
  if ('ADMISSION_BLOCKED' in reason) {
    return labelOfRawBlockCode(reason.ADMISSION_BLOCKED.reason);
  }
  if ('DATA_BLOCKED_OR_STALE' in reason) {
    return knownBlockCodeLabel(reason.DATA_BLOCKED_OR_STALE.detail) ?? '시세 지연 또는 중단';
  }
  if ('INSUFFICIENT_RISK_BUDGET' in reason) {
    return knownBlockCodeLabel(reason.INSUFFICIENT_RISK_BUDGET.reason) ?? '위험 한도 소진';
  }
  return '알 수 없는 사유';
}

/**
 * Why a daily-debrief figure could not be computed, in the words an operator needs. The set is
 * the backend's closed enum; a code this build does not know is printed as itself.
 */
const DEBRIEF_UNAVAILABLE_KO: Record<string, string> = {
  MISSING_OPENING_EQUITY_OBSERVATION: 'KST 개시 시점의 계좌 자산 관측이 없습니다',
  MISSING_CURRENT_EQUITY_OBSERVATION: '최근 계좌 자산 관측이 없습니다',
  OPENING_EQUITY_OBSERVATION_NOT_AT_KST_BOUNDARY: '개시 자산 관측이 KST 00:00 시점이 아닙니다',
  EQUITY_OBSERVATION_IDENTITY_MISMATCH: '관측한 자산의 계좌가 이 세션의 계좌와 다릅니다',
  EQUITY_OBSERVATION_MODE_MISMATCH: '관측한 자산의 모드가 이 세션과 다릅니다',
  EQUITY_OBSERVATION_AFTER_CUTOFF: '자산 관측이 집계 기준 시각보다 늦습니다',
  EQUITY_OBSERVATION_UNVERIFIED: '자산 관측이 최신이거나 검증된 상태가 아닙니다',
  SESSION_ATTRIBUTION_UNAVAILABLE: '세션이 낸 손익을 계좌 변동과 분리하지 못했습니다',
  SESSION_ATTRIBUTION_HAS_INHERITED_INVENTORY: '세션 시작 전부터 보유한 수량이 있어 세션 손익을 분리하지 못했습니다',
  SESSION_ATTRIBUTION_HAS_UNRESOLVED_ORDERS_OR_FEES: '미확정 주문이나 수수료가 있어 세션 손익을 확정하지 못했습니다',
  SESSION_FILL_AT_KST_BOUNDARY: 'KST 일자 경계 시각에 체결이 있어 일자 귀속을 확정하지 못했습니다',
  SESSION_BOUNDARY_MARK_MISSING: '일자 경계 시점의 시세가 없어 평가하지 못했습니다',
  SESSION_BOUNDARY_MARK_MISMATCH: '일자 경계 시점의 시세가 경계와 맞지 않습니다',
  ASSET_VALUATION_MISMATCH: '자산 평가 단위가 맞지 않아 합산하지 못했습니다',
  POSITION_RELEASED_UNPRICED: '보유 기록을 해제한 수량은 앱이 팔지 않아 판매 가격이 없습니다. 그래서 그 손익을 산출할 수 없습니다',
  NO_MATCHING_ALEXANDRIA_RECEIPT: '해당 일자의 복기 영수증이 없습니다',
};

/** Why the review's total PnL has no value. A code this build does not know is printed as itself. */
export function labelOfReviewMetricUnavailable(code: string): { label: string; known: boolean } {
  if (code === 'POSITION_RELEASED_UNPRICED') {
    return {
      label: '보유 기록을 해제한 수량은 앱이 팔지 않아 판매 가격이 없습니다. 그래서 총 손익을 산출할 수 없습니다',
      known: true,
    };
  }
  return { label: code, known: false };
}

export function labelOfDebriefUnavailable(code: string): { label: string; known: boolean } {
  const label = DEBRIEF_UNAVAILABLE_KO[code];
  return label ? { label, known: true } : { label: code, known: false };
}

export function labelOfLossBasis(basis: AutomationLossReferenceBasis | string | null | undefined): string {
  switch (basis) {
    case 'UTC_DAY_BASELINE':
      return '일일 개시 기준선';
    case 'LIVE_ACTIVATION_OBSERVED':
      return '활성화 시점 기준';
    case 'UNAVAILABLE':
    default:
      return '기준선 미확보';
  }
}

export function labelOfBaselineSource(source: AutomationBaselineSource | string | null | undefined): string {
  switch (source) {
    case 'OPERATOR_ATTESTED':
      return '운영자 확인 기록';
    case 'EXCHANGE_OBSERVED_DAY_START':
      return '거래소 개시 시점 관측';
    case 'PRIOR_DAY_VERIFIED_LEDGER_ROLLOVER':
      return '전일 검증 원장 이월';
    case 'DURABLE_MOCK_VENUE_SEED':
      return '모의 계좌 초기 자산';
    default:
      return '출처 미상';
  }
}

export function labelOfBaselineVerificationState(
  state: AutomationBaselineVerificationState | string | null | undefined,
): string {
  switch (state) {
    case 'VERIFIED':
      return '검증됨';
    case 'BLOCKED_INSUFFICIENT_EVIDENCE':
      return '근거 부족';
    default:
      return '미검증';
  }
}

export function labelOfDebriefCompleteness(
  completeness: AutomationDailyDebrief['completeness'] | string | null | undefined,
): string {
  switch (completeness) {
    case 'COMPLETE_WITH_TRADES':
      return '집계 완료 (거래 있음)';
    case 'COMPLETE_ZERO_TRADES':
      return '집계 완료 (거래 없음)';
    case 'PARTIAL_CUTOFF':
      return '일중 부분 집계';
    case 'NOT_CAPTURED':
    default:
      return '미집계';
  }
}

export function labelOfRegimeStatus(status: string | null | undefined): string {
  switch (status) {
    case 'READY':
      return '산출됨';
    case 'STALE':
      return '지연됨';
    case 'INSUFFICIENT_HISTORY':
      return '이력 부족';
    case 'DATA_GAP':
      return '시세 공백';
    case 'UNAVAILABLE':
    default:
      return '산출 불가';
  }
}

export function labelOfFreshness(freshness: AutomationFreshness | string | null | undefined): string {
  switch (freshness) {
    case 'FRESH':
      return '최신';
    case 'DELAYED':
      return '지연';
    case 'STALE':
      return '오래됨';
    case 'UNAVAILABLE':
    default:
      return '확인 불가';
  }
}

export function labelOfRealtimeState(state: RealtimeConnectionState | string | null | undefined): string {
  switch (state) {
    case 'READY':
      return '연결됨';
    case 'IDLE':
      return '시세 대기 · 구독 없음';
    case 'CONNECTING':
      return '접속 중';
    case 'RECOVERING':
      return '복구 중';
    case 'STALE':
      return '수신 지연';
    case 'STOPPED':
      return '중지됨';
    case 'ERROR':
      return '연결 오류';
    case 'UNAVAILABLE':
    default:
      return '확인 불가';
  }
}

export function labelOfTradingControlState(state: TradingControlState | string | null | undefined): string {
  switch (state) {
    case 'RUNNING':
      return '정상 가동';
    case 'STANDBY':
      return '대기';
    case 'PAUSED':
      return '일시정지';
    case 'DISABLED_BY_CONFIG':
      return '설정으로 비활성화';
    case 'EMERGENCY_STOP_ACTIVE':
      return '긴급 정지 걸림';
    default:
      return '확인 불가';
  }
}

export function labelOfUpbitReadMode(mode: string | null | undefined): string {
  switch (mode) {
    case 'LIVE_HTTP_READ':
    case 'LIVE_READ':
      return '실계좌 조회';
    case 'HERMETIC_MOCK':
    case 'MOCK':
      return '모의 계좌 조회';
    default:
      return '조회 모드 미상';
  }
}

export function labelOfAlexandriaFlag(key: string): string {
  switch (key) {
    case 'source_readable':
      return '원본 읽기';
    case 'canonical_identity_resolved':
    case 'canonical_identity':
      return '식별자 검증';
    case 'duplicate_safe':
      return '중복 방지';
    case 'indexed':
      return '색인 반영';
    case 'vector_indexed':
    case 'vector':
      return '벡터 색인';
    case 'graph_linked':
    case 'graph':
      return '그래프 연결';
    case 'temporal_linked':
    case 'temporal':
      return '시계열 연결';
    default:
      return '기타 검증';
  }
}
