# 전략 자동매매 연동

전략 평가→위험 검증→주문 예약→거래소 어댑터→체결 원장→재시작 복구를 기존 Rust/MCP 런타임에 연결합니다. **`automation_session_write`의 `MOCK` 모드 시작·재개는 종료(retired)되었습니다.** 실시간 모의투자는 CLI(`backcraft call paper_session_write`, `backcraft call paper_review_query`) 또는 데스크톱 모의투자 경로를 사용하며, `automation_session_write`는 실계좌 `LIVE` 세션만 시작합니다(SQLite에 남은 과거 `MOCK` 세션은 조회·중지·삭제만 가능). LIVE 주문은 별도 설정·자격증명·전역 제어·실주문 전송 스위치와 기존 위험 검증을 모두 통과해야 합니다.

## 모의 사용 (실시간 모의투자 및 과거 MOCK 기록 구분)

- **현재 실시간 모의투자 경로**: `paper_session_write` / `paper_review_query`(CLI `backcraft call` 또는 데스크톱)를 사용합니다. 업비트 공개 WebSocket 실시간 수신과 단절·재시작 시 REST 인과 백필을 수행하며 실제 거래소 주문·취소를 전송하지 않습니다.
- **과거 `MOCK` 자동화 기록(역사적 참고)**: 아래 항목은 퇴역 이전 `MOCK` 자동화 계좌의 정산 가정과 과거 격리 테스트 fixture 동작을 설명합니다. 새 `MOCK` 세션을 `automation_session_write`로 시작하지 마세요.
  - 과거 MOCK 계좌는 데이터 루트마다 하나이며 최초 1,000만 KRW, 보유 코인 0, 수수료율 0.0005에서 시작했습니다. 새 세션마다 계좌를 다시 채우지 않았고, 즉시 체결은 확정 봉 종가를 사용하는 모의 가정으로 호가·큐·실제 유동성을 재현하지 않았습니다.

## 지속 모의 세션의 지연 봉과 모델 시각

`지속 모의 · 작업`의 PaperSession은 위 자동화 MOCK 계좌와 별도인, 동결 정책·시장별 독립 가상 계좌입니다. `NEXT_BAR_OPEN`은 봉 순서에 따른 가상 체결 가정입니다. 늦게 도착한 확정 봉을 복구할 때도 모델상 봉 시가의 가상 체결을 복원할 수 있습니다. 이 시각은 거래소가 실제 주문을 체결한 시각이나 프로그램이 그 가격으로 주문할 수 있었던 시각을 입증하지 않습니다.

원천 이벤트 수신, 봉 확정, 계정 평가, 엔진 갱신과 화면 응답 수신 시각을 각각 확인해야 합니다. 공유 WebSocket의 연결·수신·복구 상태는 별도 상태 투영으로 제공하며, 확정 봉·실체결 증거와 구분합니다. [실시간 연결과 복구 계약](../mcp_guide/realtime-feeds.md)을 참고하세요. 과거 모델 시각과 실제 관측 시각을 하나의 실시간 체결 시각으로 해석하지 않습니다.

격리된 H1 진단에서는 03:00에 끝난 봉을 04:00에 처리하면서, 이미 대기 중인 가상 주문의 체결을 해당 봉의 02:00 시가 시각으로 기록했습니다. 신호는 이전 봉만 사용했으며, 체크포인트 복원 결과가 같고 같은 봉을 다시 처리해도 두 번째 체결이 생기지 않았습니다. 이 결과는 봉 순서 모델의 복구·중복 방지 검증이며, 공급자의 최초 데이터 제공 시점에 대한 Point-in-Time 검증이나 실제 주문 가능 시점의 증거는 아닙니다.

## 위험과 원장

- 실제 어댑터 잔액 형태를 사용해 목표 보유 비중을 계산합니다. 가상 백테스트 체결 상태를 실제 보유 자산으로 취급하지 않습니다.
- 계좌 범위의 예약금과 일일·주기별 사용량을 공유합니다. 동일 계좌·시장의 중복 활성 전략과 충돌하는 위험 프로필은 거부합니다.
- 수수료, 최소·최대 주문금액, 지원 주문 유형, 잔액·시세 신선도, 자산 노출, 하루 손실을 확인합니다. 검증되지 않은 가격 단위를 임의로 가정하지 않습니다.
- 원장으로 설명할 수 없는 입출금·수동 거래·잔액 변화, 가격을 확인할 수 없는 타 자산 보유, 식별자가 다른 주문 응답은 주문을 차단합니다. 단, 원화 입금만 다른 비교 가능한 조회는 서버가 같은 트랜잭션에서 자동 인정합니다(`SYSTEM_AUTO_KRW_INFLOW`, 실행 중 세션은 멈추지 않음). 자동 인정 조건과 그 밖의 흐름은 [실거래 MCP 안내](../mcp_guide/live-trading-mcp.md)의 외부 입출금 항목을 따릅니다.
- 봉·전략 체크포인트·신호를 원자적으로 저장하고 전송 전에 고유 식별자와 예약을 확정합니다. 동일 봉·주문·체결의 재처리는 중복 기록·이중 주문을 만들지 않습니다.

## 재시작과 결과 불명

접수 후 응답이 유실된 주문은 `SUBMITTED_UNKNOWN`으로 유지합니다. 조회만 수행하며 자동 재전송하지 않습니다. 부분 체결과 누적 수수료는 고유 체결 ID/증분으로 반영하며 취소와 체결의 경합에서도 체결 사실을 보존합니다.

거래소에 닿지 않은 주문은 다음 조건을 모두 만족하면 서버가 스스로 해제합니다(2026-12-22 결정, 조회 404만으로는 해제하지 않던 이전 규칙을 대체합니다).

- 식별자 조회가 "주문 없음"(404 `order_not_found`)으로 답했고, 처음 "주문 없음"으로 답한 때부터 120초 이상 지났습니다.
- 거래소 주문 ID, 체결, 비공개 스트림 기록이 하나도 없습니다.

거래소가 접수(201)로 답했고 그 본문을 해석할 수 있으며 마켓·방향·주문 유형이 이 주문과 같으면 거래소 주문 ID를 기록합니다. 본문에 식별자가 없어도 기록하지만, 다른 식별자가 있으면 기록하지 않습니다. 본문을 해석할 수 없는 201은 아무것도 기록하지 않으므로 그 주문은 결과 불명으로 남고 위 규칙으로 해제될 수 있습니다. 조회로 찾았지만 원장에 반영하지 못한 주문도 거래소 주문 ID를 기록합니다.

거래소 주문 ID가 기록된 주문은 "주문 없음"으로 해제하지 않습니다. 식별자 조회가 "주문 없음"이면 거래소 주문 ID로 다시 조회해 찾은 내용을 반영합니다. 그 조회도 "주문 없음"이면 주문을 계속 보류하며, 조회로 찾을 때까지 같은 계좌의 다른 주문도 막힙니다.

해제한 주문은 `CANCELLED`가 되고 사유는 `VENUE_ORDER_NOT_FOUND_RELEASED`입니다. 같은 트랜잭션에서 예약금도 풀립니다. 이후 세션의 `ORDER_READBACK_REQUIRED` 차단은 기존 복구 절차로 풀립니다. 조회 자체가 실패한 경우(네트워크 오류, 5xx)에는 시간이 지나도 해제하지 않습니다. 해제하거나 거래소가 거부한 주문이 나중에 거래소에서 확인되면 체결을 한 번만 원장에 반영하고, 아직 미체결이면 예약을 다시 잡습니다. 다만 비공개 스트림이 끊긴 동안 거래소에서 종료된 주문이 마지막 종료 주문 조회가 도달한 시각보다 먼저 생성된 것이면 자동으로 반영하지 못합니다. 이때는 다음 계좌 조회가 원장과 달라져 세션이 차단됩니다.

전송 전에 막힌 주문과 거래소가 오류 이름을 붙여 4xx로 거부한 주문은 기다리지 않고 바로 `REJECTED`로 끝냅니다. 거래소 거부의 사유는 `VENUE_REJECTED:<오류 이름>`입니다. 식별자에 관한 오류와 408·409 응답은 거부로 보지 않고 결과 불명으로 둡니다.

확정되지 않은 주문이 있는 동안 같은 계좌의 새 매수는 거부합니다. 매도는 예약한 채 기다렸다가 확정된 뒤 한 번만 전송합니다. 계좌 스냅샷을 조회한 뒤에 체결이나 그 수수료가 원장에 반영된 경우에도, 실행 중인 세션의 매도는 예약 전이든 후든 거부하지 않고 다음 계좌 조회까지 기다렸다가 전송합니다. 예약한 매도가 기다리는 동안에도 봉은 계속 저장합니다. 위험을 줄이는 매도에는 미체결 주문 수 한도(`max_open_orders`)와 봉당 주문 횟수 한도(`max_orders_per_interval`)를 적용하지 않습니다. 나머지 검사는 그대로 적용합니다.

제어 요청은 request ID와 순번 CAS를 사용합니다. 응답이 불명확하면 동일 요청의 영속 결과를 조회합니다. `NOT_RECORDED`는 무효과 증거가 아니며 새로운 변경 요청을 자동으로 보내지 않습니다. 재시작 복구는 주문·계좌·시세의 신뢰 가능한 최신 조회 후 허용됩니다. 중지·일시정지 상태를 임의로 실행 상태로 바꾸지 않습니다.

## 연결 범위와 활성 시간 창 (`set_window`)

자동화 읽기·쓰기는 private Desktop capability 또는 로컬 루프백 Trading MCP(`.mcp-endpoint.json`의 `read_token`/`control_token`, `backcraft mcp-stdio --role <read|control>`) 권한이 필요합니다:

- 로컬 `/mcp`(`--trading-mcp` 비활성) → 연구·실시간 공개 상태 전용(`realtime_status`만 노출, CLI `lab_status.scope.private_api`는 항상 `"UNAVAILABLE_ON_THIS_EXPOSURE"`), 실주문 전송 스위치를 변경하지 않습니다.
- `backcraft mcp-stdio --role read` → 일지·복기·감사용 읽기 전용(`LOCAL_TRADING_READ`). 쓰기 도구를 호출할 수 없으며 실주문 전송 스위치를 켜거나 변경하지 않습니다.
- `backcraft mcp-stdio --role control` → 세션·승인·자본·전역 제어 및 `live_order_control(disable)` 허용(`LOCAL_TRADING_READ_AND_CONTROL`). 단, **실주문 전송 스위치(`LIVE SEND`)를 ON으로 켜는 행위(`live_order_control(enable)`)는 데스크톱 전용**이며 MCP에서는 거부됩니다. 거래 토큰·`.mcp-endpoint.json` 내용·Upbit API 키는 인계 문서나 채팅에 넣지 않습니다.

`automation_session_write(action="set_window")`는 종료되지 않은 세션(`RUNNING`/`PAUSED`)에서 `active_from`과 `active_until` 양쪽 경계를 매 호출마다 함께 교체합니다(생략/`null`은 해당 경계 해제, 세션 상태는 변경하지 않음). 두 시각은 소수점 이하 초가 없는 UTC RFC3339 정수 초(`:SSZ`), `active_from < active_until`, `active_until > now`를 만족해야 하며, 한쪽이라도 설정하려면 `risk.hard_stop_loss_bps`(`1..=10_000`)가 필요합니다. `LIVE` 시작 자체에도 `risk.hard_stop_loss_bps`와 호가 가드(`max_orderbook_age_seconds`·`max_spread_bps`·`max_estimated_slippage_bps`, 운영자 승인값 5초·30 bps·30 bps)가 모두 필요합니다. 이 항목이 없는 기존 세션은 진입하지 않고 청산만 합니다(`LIVE_ENTRY_EXIT_GUARANTEE_MISSING`, 주문 승인과 전송 직전 모두 확인). 유효한 자본 배정이 없는 `LIVE` 세션도 매수하지 않으며(`CAPITAL_ALLOCATION_REQUIRED`) 자신이 체결한 코인만 매도할 수 있습니다(`MANUAL_HOLDING_PROTECTED`). 배정된 세션은 계좌 자산과 배정액 중 작은 값을 기준으로 주문 규모와 보유 비중을 계산하므로, 입금이 있어도 더 사거나 보유분을 줄이지 않습니다. 새 `LIVE` 세션은 이전 세션의 포지션을 이어받지 않습니다. `STOPPED`·`FAULTED`·`BLOCKED_APPROVAL` 세션의 코인에는 손절이 작동하지 않으며, 같은 계좌·마켓의 그런 `LIVE` 세션이 아직 코인을 보유하면 시작이 `LIVE_MARKET_HELD_BY_STOPPED_SESSION`으로 거부됩니다. 업비트에서 먼저 매도하거나 데스크톱에서 중지된 세션의 보유 기록을 해제한 뒤 시작합니다(해제는 `STOPPED` 세션만 가능하므로 `FAULTED` 세션은 먼저 중지합니다). 강제 손절은 `RUNNING`뿐 아니라 복구 사유 없는 `PAUSED`와 `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION` 대조 대기 중에도 세션 자신의 코인만 시장가로 매도합니다. 만료 후(`now >= active_until`) 신규 매수는 `OUTSIDE_ACTIVE_WINDOW`로 차단되며, 무포지션·미체결 없음 세션은 정상 중지되고 포지션 보유 세션은 `RUNNING`을 유지해 강제 매도 없이 하드 손절과 위험 축소 청산으로 보유 포지션을 계속 보호합니다. 복기 경로는 개별 `0→양수→0` 매매 에피소드(`trade_episodes`), 계좌 단위 KST 일일 종합 결산(`daily_settlement`, 마이그레이션 `0031` 전후 `source_digest` 버전 경계 포함), 서버 소유자 경유 알렉산드리아 확인서 저장(CLI `daily_debrief_receipt`), 전략 채택 승인 대조·감사(`automation_adoption_write` 및 `approval_check`/`adoption_policy`/`adoption_audit`), 계좌 공통 한도와 전략별 배정 자본 원장(`automation_capital_write` 및 `account_capital_cap`/`session_capital`/`capital_allocations`/`capital_events`, 단일 `Immediate` 트랜잭션 현금·수수료 예약 및 5버킷 분리)을 제공합니다. 자세한 계약은 [실거래 MCP 안내](../mcp_guide/live-trading-mcp.md)를 참고하세요.

로컬 CLI 연결이나 도구 목록 조회가 자동매매 권한을 부여하지 않습니다. 데스크톱 앱은 서명키를 소유하지 않습니다. 실거래 어댑터 코드는 구현되어도 production 효과 게이트와 명시적 승인 없이는 실행되지 않습니다. 모의 fixture의 성공은 실제 자금의 주문·취소, 공급자 인증, 운영 배포나 실계좌 장애 검증을 대신하지 않습니다. 각 검증은 실행한 소스와 환경을 별도로 기록해야 합니다.

## 실계좌 일일 시작 기준선(Daily Starting Baseline) 입력·검증·복구 계약

일일 손실 한도(`max_daily_loss_krw`)는 UTC 일자(`YYYY-MM-DD`) 경계인 `00:00:00Z` 시점의 신뢰 가능한 시작 계좌 자산 총액(`total_equity_krw`)이 입증되어야만 계산할 수 있습니다. Upbit `GET /v1/accounts` 응답은 현재 시점의 계좌 잔액만 반환하며 과거 시점(`00:00:00Z`) 잔액 조회 기능을 제공하지 않으므로, 늦게 수신된 로컬 조회 시각(`observed_at_utc > 00:00:00Z`)을 당일 시작 잔액의 증거로 사용하지 않습니다.

1. **입력 및 영속 스키마 (`0018_account_day_baseline_contract.sql`)**
   - 단일 `DatabaseOwner`(`Store`)가 `automation_account_day_baselines` 테이블을 소유합니다.
   - 각 기준선 레코드는 불변 `baseline_id`(`baseline-<sha256>`), `account_identity`, `mode`(`MOCK` | `LIVE`), `day_utc`(`YYYY-MM-DD`), `reference_time_utc`(`YYYY-MM-DDT00:00:00Z`), `source`, `verification_state`, `sufficient_for_risk_admission`, `total_equity_krw`, 자산별 수량 및 평가 근거(`assets`), 거래소 스냅샷/전일 롤오버 증거(`exchange_evidence`), 차단 사유(`block_reasons`), 불변 `baseline_digest`를 영속화합니다.
2. **출처(`AutomationBaselineSource`)와 검증 상태(`AutomationBaselineVerificationState`) 구분**
   - `OPERATOR_ATTESTED`: 운영자가 직접 입력한 시작 잔액입니다. 거래소가 입증한 자정 사실이 아니므로 감사·복구 기록으로만 영속화되며 `BLOCKED_INSUFFICIENT_EVIDENCE`(`sufficient_for_risk_admission = false`, `OPERATOR_ATTESTED_BASELINE_REQUIRES_EXCHANGE_VERIFICATION`) 상태로 보존됩니다.
   - `EXCHANGE_OBSERVED_DAY_START`: 당일 `00:00:00Z`에 관측·수신된 거래소 스냅샷(`observed_at_utc == 00:00:00Z` 및 `received_at_utc == 00:00:00Z`)과 일치할 때만 `VERIFIED`로 승격됩니다. 자정 이후 늦게 수신된 스냅샷(`observed_at_utc > 00:00:00Z`)은 `LATE_LOCAL_BALANCE_RECEIPT_NOT_HISTORICAL_EVIDENCE` 사유로 차단(`BLOCKED_INSUFFICIENT_EVIDENCE`)됩니다.
   - `PRIOR_DAY_VERIFIED_LEDGER_ROLLOVER`: 전일(`day_utc - 1 day`)의 `VERIFIED` 기준선이 존재하고, 전일 기준선 + 원장 체결(`automation_fills`) - 누적 수수료(`automation_fee_accruals`)가 당일 거래소 스냅샷 및 입력 자산 수량과 정확히 일치할 때만 `VERIFIED`로 승격됩니다.
   - `DURABLE_MOCK_VENUE_SEED`: `MOCK` 세션 전용 초기/일일 기준선 출처입니다(`LIVE` 세션에서는 거부).
3. **자산별 평가 근거(`AutomationAssetValuationBasis`)**
   - `KRW`는 `QUOTE_CURRENCY_PARITY`(단가 `1`)만 허용합니다.
   - 수량이 `0`인 비-KRW 자산은 `ZERO_BALANCE` 또는 `FINALIZED_CANDLE_CLOSE`를 사용할 수 있습니다.
   - 보유 수량이 있는(`free + locked > 0`) 비-KRW 자산은 당일 `00:00:00Z` 확정 봉 종가(`FINALIZED_CANDLE_CLOSE`)가 확인되어야 `VERIFIED`로 인정됩니다. 확정 봉이 없으면 `MISSING_FINALIZED_MIDNIGHT_CANDLE_MARK:<SYMBOL>`, 운영자 임의 단가(`OPERATOR_ATTESTED_PRICE`)를 사용하면 `OPERATOR_ATTESTED_VALUATION_INSUFFICIENT:<SYMBOL>` 사유로 차단됩니다.
4. **무음 보정 금지 및 즉시 거부(Fail-Closed)**
   - 외부 입출금·수동 거래로 인한 원장 불일치(`baseline + fills - fees != snapshot`), 미종결 주문(`RESERVED`, `SUBMITTED_UNKNOWN`, `OPEN`, `PARTIALLY_FILLED`, `NEEDS_RECONCILIATION`) 존재, 거래소 스냅샷의 비-0 보유 자산 누락, 동일 `(account_identity, day_utc)` 중복 등록(다른 `request_id`), 다른 계좌 식별자·모드, 날짜 불일치(`reference_time_utc` 일자 != `day_utc` 또는 `day_utc != 현재 UTC 일자`), 자정이 아니거나 미래인 기준 시각은 조용히 보정하지 않고 즉시 거부(`Conflict` / `InvalidConfig`)합니다.
5. **Desktop MCP 및 네이티브 GUI 연결**
   - `automation_session_write`(`action: "record_baseline"`)와 `automation_session_query`(`action: "baseline"`)로 기준선 입력·검증·조회를 수행하며, `AutomationAccountRiskProjection`의 `day_baseline` 및 `admission_block_reasons`(`DAY_BASELINE_MISSING`, `DAY_BASELINE_UNVERIFIED` 등)로 세션 상태와 함께 반환됩니다.
   - 데스크톱 앱은 자격증명을 소유하거나 노출하지 않고 Rust가 계산한 기준선·손실 기준 상태와 차단 사유를 표시합니다.

## Upbit 공식 정산 규약 및 검증 계약

- **확인 일자**: `2026-10-14`
- **적용 범위**: Upbit 원화(`KRW-*`) 현물 마켓의 지정가 매수/매도(`limit`), 시장가 매수(`price`), 시장가 매도(`market`) 주문 접수·단건 조회·취소·계좌 잔액 정산
- **공식 근거 URL**:
  - 주문하기 (`POST /v1/orders`): `https://global-docs.upbit.com/reference/new-order`
  - 개별 주문 조회 (`GET /v1/order`): `https://global-docs.upbit.com/reference/order-info`
  - 주문 가능 정보 (`GET /v1/orders/chance`): `https://global-docs.upbit.com/reference/available-order-information`
  - 주문 취소 접수 (`DELETE /v1/order`): `https://global-docs.upbit.com/reference/cancel-order`
  - 전체 계좌 조회 (`GET /v1/accounts`): `https://global-docs.upbit.com/reference/overall-account`
  - 호가 정책 조회 (`GET /v1/orderbook/instruments`): `https://global-docs.upbit.com/reference/orderbook-supported-level`

### 공식 문서로 확인하여 구현·검증한 정산 규약
1. **접수 응답(`POST /v1/orders`)과 조회 사실(`GET /v1/order`)의 분리**:
   - `POST /v1/orders` 및 `DELETE /v1/order` 응답은 주문 접수/취소 요청의 식별자(`uuid`, `identifier`, `market`, `side`, `ord_type`) 확인(`validate_submit_ack_identity`)에만 사용하며 체결·수수료 정산 근거로 사용하지 않습니다.
   - 모든 체결(`trades`), 누적 체결 수량(`executed_volume`), 수수료(`reserved_fee`, `remaining_fee`, `paid_fee`), 잠금 금액(`locked`)은 `GET /v1/order` 응답(`validate_order_update`)으로만 검증·반영합니다.
2. **주문 유형별 수량·금액·수수료·잠금 계약 (`rust_decimal::Decimal`, 허용 오차 `0`)**:
   - **지정가 매수 (`side = "bid"`, `ord_type = "limit"`)**: `volume`과 `remaining_volume` 필수, `executed_volume + remaining_volume == volume`, `sum(trades.funds) <= executed_volume * price`, `paid_fee + remaining_fee <= reserved_fee`.
   - **지정가 매도 (`side = "ask"`, `ord_type = "limit"`)**: `volume`과 `remaining_volume` 필수, `executed_volume + remaining_volume == volume`, `sum(trades.funds) >= executed_volume * price`, 매도 수수료는 매도 대금(`KRW`)에서 차감되므로 `reserved_fee == 0`, `remaining_fee == 0`, 체결 시 `paid_fee >= 0` 허용 (`executed_volume == 0`이면 `paid_fee == 0`).
   - **시장가 매수 (`side = "bid"`, `ord_type = "price"`)**: 주문 총액(`price`)으로 접수하며 Upbit 규약상 `volume`과 `remaining_volume`이 `null`일 수 있습니다(`None` 허용, 값이 있으면 `== 0`). `sum(trades.funds) <= budget`, `paid_fee + remaining_fee <= reserved_fee`.
   - **시장가 매도 (`side = "ask"`, `ord_type = "market"`)**: 주문 수량(`volume`)으로 접수하며 `executed_volume + remaining_volume == volume`, 매도 수수료는 매도 대금에서 차감되므로 `reserved_fee == 0`, `remaining_fee == 0`, 체결 시 `paid_fee >= 0`.
   - **개별 체결(`trades`) 정합성**: `trades_count == trades.len()`, 각 체결의 `uuid` 중복 금지, `trade.market == request.market`, `trade.side == request.side`, `trade.price * trade.volume == trade.funds`(정확한 Decimal 일치, epsilon 없음), `sum(trades.volume) == executed_volume`, `order.created_at <= trade.created_at <= now`.
   - **부분 체결 후 취소 (`state = "cancel"`)**: `executed_volume > 0`인 상태에서 취소되면 기체결 수량(`executed_volume`)과 기지불 수수료(`paid_fee`)는 보존하고 `remaining_fee == 0`, `locked == 0`으로 정산합니다.
   - **중복 체결 조회 및 재시작 보호**: 이미 원장(`automation_fills`)에 기록된 `trade_uuid`는 건너뛰고, 수수료는 `paid_fee - order.paid_fee_krw` 증분만 `automation_fee_accruals`에 적립합니다(`paid_fee < order.paid_fee_krw` 역행 시 `DataCorrupt` 차단).

### 공식 문서로 입증할 수 없어 차단(Fail-Closed)으로 유지하는 항목
- 개별 체결에서 `price * volume != funds`가 발생하는 비표준 절사·반올림
- 시장가 매수(`ord_type = "price"`) 체결 진행 중 잔여 KRW 더스트 잠금 해제 시점의 비결정적 변동 또는 종결(`done`/`cancel`) 후 `locked != 0` 잔류
- 자체체결방지(`smp_type`) 발동 시 문서화되지 않은 부분 취소·수수료 변형
- 외부 입출금·수동 주문이 섞인 계좌의 자동 재기준화(Rebasing)

## 검증된 범위와 실거래 준비 상태

- **MOCK 및 로컬 결정론적 검증 완료**:
  - 실계좌 일일 시작 기준선(`EXCHANGE_OBSERVED_DAY_START` 자정 검증, `PRIOR_DAY_VERIFIED_LEDGER_ROLLOVER` 전일 원장 연속성 검증, `OPERATOR_ATTESTED` 및 자정 이후 스냅샷 차단, 외부 입출금·중복·타 계좌·날짜 불일치 거부) 단위 테스트 및 실제 loopback MCP 입력·조회·재시작 보존 검증 완료.
  - Upbit 정산 규약(ACK와 GET 분리, 지정가/시장가 매수·매도, 부분 체결 후 취소, 시장가 매수 nullable 잔량, 매도 대금 차감 수수료, 중복 체결 ID 차단, 응답 유실 `SUBMITTED_UNKNOWN` 복구) 결정론적 검증 완료.
  - 네이티브 macOS GUI 컴파일 및 격리 fixture 실행(정상·차단·연결 복구 상태) 검증 완료.
- **실제 거래소에서 검증하지 않은 범위**:
  - 실제 Upbit 인증 API 호출(`GET /v1/accounts`, `POST /v1/orders`, `GET /v1/order`, `DELETE /v1/order`) 및 실자금 주문·취소·체결·실계좌 장애 복구는 수행하지 않았습니다.
- **LIVE admission에 남아 있는 차단 사유**:
  - 서버 시작 시 고정되는 실행 정책에서 실거래가 꺼져 있는 경우 (`LIVE_TRADING_DISABLED`)
  - 서버 거래 제어 승인 비활성 (`LIVE_GRANT_INACTIVE`, 시작 요청은 세션을 만들지 않고 `BLOCKED_EVIDENCE`로 거부합니다)
  - 실계좌의 당일 `00:00:00Z` 거래소 관측 스냅샷 또는 전일 검증된 기준선+원장 롤오버 증거가 없는 경우 (`DAY_BASELINE_MISSING` / `DAY_BASELINE_UNVERIFIED`)
  - 당일 `00:00:00Z` 확정 봉 또는 최신 잔액·시세·호가 단위(`UPBIT_ORDERBOOK_INSTRUMENTS`) 미확인 상태

