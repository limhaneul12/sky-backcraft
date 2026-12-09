---
name: backcraft-experiment
description: Sky Backcraft에서 업비트 데이터 수집·정기 수집, 정책 버전 관리와 멀티 타임프레임 백테스트를 계획·실행한다. 기존 결과 분석은 backcraft-results, 후보 스윕·워크포워드·공유자본 연구는 backcraft-research를 사용한다.
---

# Backcraft 실험 실행

요청한 정책·기간·가정을 그대로 동결해 재현 가능한 **과거 백테스트·모의 실험**을 만든다.
지원 범위는 Upbit 공개 데이터, 업비트 KRW 마켓 전체(요청 심볼은 실행 시 라이브 마켓 카탈로그로 검증), long/cash다. 이 스킬의 과거 백테스트 범위에는 실제 주문·계좌 접근이 포함되지 않는다.
Sky Backcraft v3 3단계 파이프라인은 **① AI 정책 작성(`policy_write`) → ②-A 과거 백테스트(`plan_backtest`/`run_backtests`) → ②-B 실시간 모의투자(`paper_session_write`: Upbit WebSocket 실시간 수신, 단절·재시작 시 누락 구간 REST 인과 보충 후 WS 자동 복귀) → ③ 실투자(`automation_session_write`, `LIVE` 실계좌 전용)** 순서로 분리된다.
**절대로 `automation_session_write`에서 `MOCK` 모드를 시작하지 않는다.** 중복된 `MOCK` 자동매매 모드는 MCP에서 퇴역했으므로 실시간 모의투자는 반드시 `paper_session_write`를 사용하고, `automation_session_write`는 실계좌 `LIVE` 전용으로만 사용한다. 또한 MCP를 통한 외부 Evidence 등록 기능은 퇴역해 제공되지 않는다.
실거래 전송·`LIVE` 전략 세션 제어 요청은 [거래 제어 안내](../../docs/live-trading-mcp.md)의 별도 private MCP 경로를 따른다. 연구 실행 요청을 실주문 ON 승인으로 해석하지 않는다. (`automation_session_write(start, mode="LIVE")`의 선택적 `risk.hard_stop_loss_bps`(1~10,000 bps)는 `actual_qty > 0`, `hard_stop_loss_bps > 0`, `strategy_reference_price > 0`을 모두 만족할 때만 `PositionProtectionState.protection_active`가 활성화되며, `stop`의 `stop_report`는 사용자 기존 보유(`UserHeld`)를 건드리지 않고 전략 보유(`StrategyAcquired`)와 구분한다.)
요청한 단계까지만 수행한다. 정책 저장만 요청받으면 수집·실행으로 이어가지 않는다.

## 접속과 요청 확인

- 연결된 MCP에서 실제 도구 이름과 입력 스키마를 확인하고 `lab_status`로 시장 범위, 실행 가능 상태와 한도를 읽는다. 플랫폼별 도구 접두사는 발견된 이름을 따른다. `lab_status.cli_only_tools`에 있는 도구는 MCP 목록에 없으므로 아래 "CLI로 실행하는 도구"를 따른다.
- 소스 문서와 연결 서버의 버전은 다를 수 있다. `code_revision`, `source_digest`, `implementation_status`, `verification_receipt`를 읽고 실제 제공되는 action만 사용한다. `VERIFIED`는 해당 빌드의 검증 증거이지 수익성·현재 외부 서비스·소비자 연결 성공의 보증이 아니다. `IMPLEMENTED_UNVERIFIED`만으로 기능이 없다고 단정하지 않는다.
- 실행 중인 MCP가 있으면 이를 사용한다. 연결이 없으면 사용 가능한 연결 정보나 저장소 위치를 확인한다. 임시 터널 주소, 과거 run/dataset ID, API 키를 지어내지 않는다.
- 같은 데이터 루트를 소유한 서버가 실행 중이면 `spot-lab call`/`tools`/`tool-schema`만 쓴다. 이 명령들은 루트를 열지 않고 그 서버에 요청을 보낸다. 루트를 직접 여는 `spot-lab policy-write`, `research-suite`, `collection-schedule`, `storage-maintenance`, `plan`, `collect` 등은 실행하지 않으며 SQLite를 직접 수정하지 않는다.
- **실험 실행 시에만** 시장, UTC `[start,end)`, 데이터·판단·체결 주기, warmup, 정책 revision, 초기자본, 비용, 체결/종료 규칙과 시장규칙 가정을 확인한다. 사용자가 이미 지정한 값은 재확인하지 않는다. 누락된 필수 입력(기간·시장·주기·정책·경제적 가정 등)만 묻고, 명시적으로 시나리오 제안을 요청받았다면 가정과 역사적 미검증 여부를 구분한다.
- 금액·수량·비중·bps는 스키마에 맞는 decimal 문자열이다. KST 입력은 UTC로 변환하되 기간을 임의로 늘리거나 줄이지 않는다. 예제의 날짜·수수료·호가규칙을 현재 사실이나 사용자 설정으로 자동 채택하지 않는다.
- BTC/ETH/XRP 외 심볼은 사용자가 지정하거나 사용자와 합의한 경우에만 선택한다. 호가단위·수량단위·최소주문금액 같은 시장규칙은 실험 입력이므로, 소형 코인에서는 실제 규칙과 다른 가정이 체결 시뮬레이션의 신뢰도를 떨어뜨린다는 점을 결과 해석 전에 밝힌다.

## CLI로 실행하는 도구

- 이 스킬의 `policy_write`, `preflight_backtest`, `plan_backtest`, `paper_session_write`, `collection_schedule`은 공개 MCP 목록에 없다(`lab_status.cli_only_tools`). 서버가 있는 컴퓨터의 셸에서 `spot-lab` CLI로 실행한다. `cli_only_tools`가 비어 있는 연결에서는 MCP로 바로 부른다. `dataset_query`, `collect_data`, `run_backtests`, `job_control` 같은 나머지 연구 도구는 MCP로 부르고, 같은 이름으로 `spot-lab call`에도 쓸 수 있다.
- `spot-lab tools`: 도구마다 이름, `read`/`write`/`destructive`, 요약을 한 줄씩 출력한다.
- `spot-lab tool-schema <tool> [--action <name>]`: 입력 JSON Schema 한 줄. 전체 스키마가 크므로(`policy_write` 약 40 KB) `--action`으로 필요한 변형만 본다.
- `spot-lab call <tool> --request <file | ->`: 요청 JSON을 임시 파일에 쓰고 경로를 넘기거나, `--request -`로 stdin에 넘긴다. 성공하면 결과 JSON 한 줄을 stdout에 쓰고 종료 코드 0이다(`--pretty`는 들여쓰기). 도구 오류는 stderr에 JSON(`{"error","hint","tool"}` 또는 `{"code":-32602,"message",...}`)을 쓰고 종료 코드 1이다. `hint`의 `error_code`, `offending_field`, `retryable`, `minimal_fix_hint`를 읽는다.
- 데이터 루트는 `--data-root`, 없으면 비어 있지 않은 `SPOT_LAB_DATA_ROOT`, 없으면 `data`다. CLI는 그 루트의 `.cli-endpoint.json`으로 실행 중인 서버를 찾는다. 데스크톱 앱의 루트는 `~/Library/Application Support/Sky Backcraft/research`다. 서버가 없으면 `NETWORK_UNAVAILABLE: no running spot-lab server owns data root …`가 나온다. 이때 서버를 새로 띄우지 말고 사용자에게 알린다. HTTP 프록시 변수가 있으면 `NO_PROXY=127.0.0.1`이 필요하다.
- 도구를 처음 부르기 전에 `references/cli-<tool>.md`를 읽는다. 완전한 요청 예제, 실제 응답, 자주 나는 오류가 있다.
- 셸이 없는 에이전트는 실행할 명령과 요청 JSON을 그대로 사용자나 운영자에게 주고 결과를 붙여 달라고 요청한다. 실행한 척하거나 다른 MCP 도구로 대신하지 않는다.

## 정책 선택 또는 작성

1. `policy_query`의 `list`로 현재 head를 찾고 `get`으로 정확한 정의를 읽는다. 실행용 참조는 반환된 `{policy_id, revision_id, definition_digest}` 전체를 보관한다.
2. 기존 정책 실행만 요청받았다면 수정하지 않는다. 수정 요청은 전체 정의를 복사해 의도한 부분만 바꾸고 `policy_write(action="revise")`에 현재 `expected_parent_revision_id`와 새 `request_id`를 넣는다. 새 정책은 `action="create"`다.
3. 부모 revision 충돌이면 읽어 둔 원본·의도한 변경·최신 head를 비교한다. 필드와 의미가 독립적임을 확인한 변경만 최신 부모와 새 request ID로 다시 적용한다. 동일 필드나 연관 조건이 충돌하면 차이를 제시하고 사용자 선택을 받는다. 기존 revision과 과거 실행은 보존한다.
4. `BUILTIN` 매개변수 변경뿐 아니라 전체 프로그램을 `RULES`로 교체할 수 있다. family는 분류용 메타데이터이므로 이름이 S1이라고 실행 로직도 S1이라고 단정하지 않는다.
5. 사용자 정의 정책은 유한 JSON DSL이다. 지원하지 않는 로직을 임의의 Python/Rust/SQL 코드로 제출하지 않는다. 복잡한 중첩 JSON AST를 직접 수작업으로 조립하기 전에 `policy_write({action:"compile_preview", decision_interval?:"m15", spec:{name, description, indicators:[{id, expr}], states:[{id, initial, scope?, next}], rules:[{id, role?, when, target}], fallback, signal_expiry?}})`를 호출하면 간결 수식(예: `"ema(close, 20)"`, `"ema(close, 50, interval=h1, market=KRW-BTC)"`, `"position == LONG and liquidation_net_return_bps <= -120"`)을 검증된 정규 `PolicyDefinition` JSON AST로 컴파일하고 `(market, interval)`별 최소 `warmup_bars`, `condition_roles` 경로(`ENTRY_QUOTA` 등), 정적 경고(`static_warnings`: 미사용 지표/상태, 진입 규칙에 가려진 청산 규칙 `EXIT_SHADOWED_BY_EARLIER_RULE` 등)를 DB 저장 없이 즉시 반환한다. 순서상 첫 조건이 선택되며 상태 갱신은 모두 이전 상태를 읽는다(단, `scope: "EPISODE"` 상태 슬롯은 포지션 재진입 및 Cash 상태에서 `initial` 값으로 자동 초기화되며 같은 바의 규칙 평가에 즉시 반영된다). `HOLD`는 실제 보유 비중 유지이지, 미체결 목표의 기억이 아니다. 필요한 기억은 명시적 state(`scope: "RUN"` 또는 `"EPISODE"`, JSON 스키마상 `"GLOBAL"`/`"EPISODE"`)로 표현한다. `condition_roles`에 `"ENTRY_QUOTA"` 역할 라벨을 선언할 때는 `state < 양의 정수 상수`(`used < limit`) 비교 조건식만 지정할 수 있다(role은 evaluator 분기를 바꾸지 않는 메타데이터이며, 자동매매 dashboard/분석에서 정수 진입 한도 사용량을 분리 표시한다). `RULES` 지표(`PolicyIndicatorKind`)는 기본 가격·거래량(`OPEN`, `HIGH`, `LOW`, `CLOSE`, `VOLUME`, `QUOTE_TURNOVER`), 이동평균·모멘텀·변동성(`SMA`, `EMA`, `RSI`, `SAMPLE_VOL`, `ANNUAL_VOL`, `PRIOR_HIGH`, `PRIOR_LOW`), 그리고 고급 지표(`ATR`, `BOLLINGER_UPPER`, `BOLLINGER_LOWER`, `BOLLINGER_BANDWIDTH`, `BOLLINGER_PERCENT_B`, `MACD_LINE`, `MACD_SIGNAL`, `MACD_HISTOGRAM`, `Z_SCORE`, `ROC`, `DRAWDOWN_FROM_HIGH`)를 지원하며, 기본 포지션·시각 연산자(`HELD_BARS`·`HELD_SECONDS`·`ACTUAL_WEIGHT`·`ACTUAL_QTY`·`ENTRY_PRICE`·`UNREALIZED_RETURN_BPS`·`TRAILING_DRAWDOWN_BPS`·`UTC_HOUR`·`UTC_MINUTE`), 실제 체결원가·수수료·청산 순손익·워터마크 연산자(`AVG_ENTRY_PRICE`·`AVG_COST_PRICE`·`COST_BASIS_KRW`·`ALLOCATED_ENTRY_FEE_KRW`·`TOTAL_COST_BASIS_KRW`·`COST_RETURN_BPS`·`GROSS_UNREALIZED_PNL_KRW`·`NET_UNREALIZED_PNL_KRW`·`NET_UNREALIZED_RETURN_BPS`·`LIQUIDATION_NET_PNL_KRW`·`LIQUIDATION_NET_RETURN_BPS`·`ROUND_TRIP_COST_KRW`·`ROUND_TRIP_COST_BPS`·`EPISODE_PEAK_CLOSE`·`EPISODE_TROUGH_CLOSE`·`PEAK_COST_RETURN_BPS`·`COST_TRAILING_DRAWDOWN_BPS`·`PEAK_LIQUIDATION_NET_PNL_KRW`·`PEAK_LIQUIDATION_RETURN_BPS`), 캔들 마이크로스트럭처 연산자(`BAR_RANGE_BPS`·`BAR_BODY_BPS`·`CLOSE_LOCATION`), 에피소드 체결 이벤트 연산자(`EPISODE_FILL_COUNT`·`LAST_FILL_PRICE`·`SECONDS_SINCE_LAST_FILL`·`MOVE_SINCE_LAST_FILL_BPS`)와 조합해 원가 기반 익절/손절/수수료 방어/트레일링 스톱/스캘핑 규칙을 선언적으로 구성할 수 있다. 단타·인트라데이 `RULES` 정책에서는 진입 조건보다 손절·트레일링·익절·최대 보유 시간(`HELD_BARS`/`HELD_SECONDS`) 같은 **청산 규칙(Exit-First)을 `rules` 배열 앞쪽에 먼저 선언**해 보유 중 청산이 진입 조건에 가려지지 않게 한다.

등록/수정 후 반환된 revision을 다시 확인한다. 선언된 정책 warmup을 쓰는 새 실험은
schema `3.0`, `strategies: []`, `policy_selections: [정확한 참조들]`,
`causal_execution: "DECLARED_POLICY_WARMUP"`, `pit_policy: "STRICT_PIT"`를 사용한다.
기존 v1/v2 재현 요청은 원래 계약을 유지한다. v2에는 `causal_execution`을 넣지 않는다.

## 멀티 타임프레임·크로스마켓 정책 및 체결·보호 옵션

- indicator의 `source_interval`로 `m1/m5/m15/h1/h4/d1`을 지정할 수 있고, 선택적 `source_market`(예: `"KRW-BTC"`)으로 대장주 등 다른 업비트 KRW 마켓의 완성 봉 지표를 인과적으로 참조할 수 있다. 예를 들어 H1 `KRW-BTC` EMA50/200 추세 필터와 대상 종목 M15 RSI14, M5 EMA20 조건을 M1에서 실행할 수 있다. 정확한 DSL은 [정의 스키마](../../docs/schema/policy-definition.json)를 따른다.
- source bar의 close가 decision time 이하인 완성 봉만 사용한다. native interval dataset이 있으면 사용하고, 없으면 지원되는 finer feed를 UTC 경계로 집계한다. constituent 누락·partial bar는 보간하지 않는다. 외부 `source_market`을 참조하는 정책을 백테스트할 때는 `dataset_ids`에 해당 참조 마켓·주기의 평가 구간과 선언 warmup을 모두 포함해야 하며, 누락 시 `BLOCKED_DATA`로 fail-closed 처리된다. `paper_session_write`도 외부 `source_market` 정책을 받는다. 세션은 참조 마켓의 `(source_market, source_interval)` 완성 봉 피드를 함께 구독하고, 참조 봉이 아직 도착하지 않았으면 그 결정을 보류한다. 업비트는 거래가 없는 구간에 캔들을 만들지 않으므로, 참조 마켓에 빈 구간이 생기면 제공자 부재 증명이 확보될 때까지 기다리고 중간 누락이 확인되면 `RECOVERY_REQUIRED`(`FeedGap`)로 멈춘다. 유동성이 얕은 마켓을 참조로 쓰면 세션이 자주 멈출 수 있다. paper shadow 재생은 외부 `source_market` 정책을 `InvalidConfig`로 거절하고, 리뷰 감사의 소스 지표 대조는 `Unsupported`로 보고한다.
- 실행 범위와 각 `(source_market, source_interval)`의 실제 warmup을 함께 확보한다. M1의 50개 봉이 H1 EMA50의 warmup을 충족한다고 계산하지 않는다. 데이터 한도가 부족하면 계획의 거절 이유와 범위 조정 조건을 전달한다.
- 체결 정책(`ExperimentSpec.execution`)은 `NEXT_BAR_OPEN`, 매수 전용 `PASSIVE_BUY`, 그리고 매수·매도 양방향 패시브 지정가인 `PASSIVE_LIMIT`(`buy_offset_bps`, `sell_offset_bps`, `penetration_ticks`, `fill_fraction`, `ttl_execution_bars`, `participation_cap`)을 지원한다. 또한 선택적 `ExperimentSpec.protection`(`PositionProtectionPolicy`: `hard_stop_loss_bps`, `take_profit_bps`, `trailing_stop_bps`, `intrabar_path`: `"PESSIMISTIC_FIRST"` | `"ADAPTIVE_OPEN_PROXIMITY"`)으로 바 내부 OCO 손절·익절·트레일링 스톱을 동결해 검증할 수 있다.

## 데이터 → 계획 → 실행

- 먼저 `dataset_query`로 요청 범위·주기·warmup에 맞는 기존 스냅샷을 찾는다. 적합하지 않으면 `collect_data`에 명시적 `CollectRequest`를 제출한다. 수집 범위와 warmup을 합친 크기도 한도에 포함된다.
- 수집 작업의 terminal output에서 `dataset_id`를 얻어 coverage·quality를 확인한다. 점검 공지와 일치해도 `UNKNOWN` 또는 `BLOCKED_DATA`가 자동 해제되지는 않는다. 가격 보간, 시간 삭제, 가짜 봉으로 통과시키지 않는다.
- 여러 dataset을 한 계획에 넣을 때 같은 시장·같은 interval의 충돌하는 관측 중복을 피한다. 서로 다른 source interval의 같은 시간 범위는 MTF 입력일 수 있다. 파생 dataset에는 원본 dataset closure도 포함한다.
- 요청의 예상 이벤트 규모와 한도를 먼저 가늠하려면 `preflight_backtest`(`spot-lab call preflight_backtest`, 요청 본문이 `ExperimentSpec`; 서버 없이 같은 계산을 하는 `spot-lab preflight --request <spec>`도 있다)를 사용한다. DB·데이터셋·정책·계획·작업을 읽거나 쓰지 않는 순수 계산이며 `request_size`, `active_limits`, `within_limits`, `exceeded_limits`, `segment_mode_guidance`를 반환한다.
- 전체 `PlanRequest`를 `plan_backtest`에 제출한다. 예제의 schema와 사용하려는 실행 계약을 확인하고 revision 참조·warmup·필수 가정을 모두 채운다.
- `capital_mode`가 없거나 `INDEPENDENT_MODELS`면 `run_backtests`를 사용한다. 공유자본 연구는 계획에 `SHARED_PORTFOLIO`를 지정하고 [backcraft-research](../backcraft-research/SKILL.md)의 `portfolio_backtest` 경로를 사용한다. 독립 계정들을 합쳐 공유 포트폴리오로 간주하지 않는다.
- 계획의 `admissions`, `warnings`, `active_limits`, `request_size`를 읽는다. 한도 거절의 requested/allowed/excess와 줄일 조건을 전달한다. 분할·기간 축소·종목/정책 제외는 사용자 지시나 이미 합의한 범위에 따라 명시적으로 정하고 새 요청으로 남긴다.
- 기간을 여러 독립 run으로 나누면 각 run이 현금과 초기 정책 상태에서 다시 시작하므로, 단일 연속 실험과 동등하다고 보고하지 않는다. 단일 연속 실행 내부 분할이 필요하면 독립 `BACKTEST`의 `run_backtests` 요청에 선택적 `split_at_utc`를 지정한다(`split_at_utc`는 평가 범위 내 **실행 주기(`execution_resolution`) 경계의 interior open**이어야 하며, 분할 지점 전후를 하나의 원장과 단일 기말 회계로 유지하고 요약에 `split_at_utc`를 기록한다; 내부 분할이 단일 run 이벤트 한도를 늘리지는 않는다). 공유자본 `PORTFOLIO_BACKTEST`의 `split_at_utc`(공유 `decision_interval` interior close)는 `backcraft-research` 경로를 따른다.
- MCP를 통한 외부 Evidence 등록은 지원하지 않으므로(퇴역) Evidence를 새로 등록하려 하거나 꾸며 넣지 않는다. 기존 Evidence가 없는 S5/coverage control의 차단은 수익률 0이 아니며, 사용자가 요청한 실험에 차단 모델이 있어도 임의로 제외하지 않고 계획에 `BLOCKED_EVIDENCE`로 표시한다.
- 실행할 계획에서 반환된 `id`와 `input_digest`를 그대로 사용한다:

```text
run_backtests({request_id: 실행 요청 ID, plan_id: 계획.id, input_digest: 계획.input_digest})
job_control({action: "get", job_id: 반환된 job.id})
```

## 작업과 재시도

- `transport.progress_stream=false`이면 작업 진행은 `job_control` polling이다. 정기 캔들 수집과 실시간 호가·자동 push를 혼동하지 않는다.
- 제출 응답은 완료 증거가 아니다. `job_control(get)`으로 해당 attempt의 terminal 상태와 output을 확인한다. `PARTIAL`, `BLOCKED`, `FAILED`, `CANCELLED`, `INTERRUPTED`를 `COMPLETED`와 구분한다.
- polling은 연속 호출 대신 간격과 작업에 맞는 유한 관찰 시간을 둔다. 관찰 시간이 끝나면 job ID와 현재 상태를 남긴다. 사용자가 중단을 요청하지 않았다면 관찰 만료만으로 취소하지 않는다.
- `request_id`는 동일한 정규화 요청의 멱등성 키다. 내용을 바꾸면 새 ID를 사용한다. timeout/`OUTCOME_UNKNOWN`이면 기존 job 또는 history에서 durable 상태를 먼저 조회한다. 새 ID로 같은 작업을 중복 제출하지 않는다.
- `job_control(retry)`는 새 attempt를 만든다. 원인과 기존 상태를 확인한 뒤 사용자 요청 범위에서만 유한하게 재시도한다. `cancel`은 취소 요청일 뿐, terminal 확인 전 완료라고 말하지 않는다.
- 진행 건수는 `count_unit`과 함께 읽고 `null`을 0으로 바꾸지 않는다. 서버의 파일/큐/이벤트 제한을 우회하지 않는다. MCP 도구 에러 응답에 `structuredContent`(또는 `RESOURCE_LIMIT` 본문의 `hint`, `spot-lab call`이면 stderr JSON의 `hint`/`data`)가 포함되면 `error_code`, `retryable`, `offending_field`, `requested`, `allowed`, `minimal_fix_hint`를 읽어 최소 수정으로 요청을 교정한다.

## 정기 수집·신선도·복구

- 정기 수집을 요청받았을 때 `collection_schedule(action="create", request=...)`를 사용한다. request에는 시장·interval·lookback_bars·cadence_seconds·retry와 선택적 freshness_policy를 넣는다. 실제 schema/한도를 따르며 기본 cadence 하한은 60초다. 서버 runtime이 켜져 있을 때 완성 캔들을 수집한다.
- 기존 schedule 점검은 `list/get`, 신선도 확인은 `freshness`를 사용한다. 소스 지연과 수집기 지연을 구분해야 할 때만 `probe_source:true`로 실제 source를 조회한다. 단순 최신 boundary 누락을 바로 true gap으로 단정하지 않는다.
- durable `recovery_state`는 `active/degraded/recovery_wait/probing/backfilling/verifying_freshness/operator_required`다. `failure_class`, `recovery_attempt_count`, `last_probe_at`, `last_recovery_at`, `pending_gap`, `backfill_job_id`, `next_recovery_at`을 같이 읽는다. backfill job 완료만으로 복구 완료를 선언하지 말고 `active`와 시장별 latest/gap 상태를 확인한다.
- transient failure의 bounded backoff·backfill은 기존 scheduler가 소유한다. 별도 collect job을 중복 생성하거나 schedule 소유 job을 직접 retry/cancel하지 않는다. permanent 설정 오류는 원인 해결 후 요청 범위에 맞게 Resume한다.
- pause/resume 응답의 `mutation_outcome`을 읽는다. 응답 손실이나 `RECONCILIATION_REQUIRED`는 get으로 durable 상태를 먼저 확인한다. 새 schedule을 만들어 우회하지 않는다.

완료 보고는 수행한 단계에 맞춘다. 정책 작업이면 revision, 수집이면 dataset/job ID,
실험이면 run/job ID·revision·input digest·가정·완료/차단 모델 수를 남긴다.
실패/미확인 범위를 구분하고 수익성이 검증됐다는 결론을 만들지 않는다.

## 제출·재시도의 입력 검증

작업 제출·재시도 시 서버는 필요한 dataset·plan·raw·policy·evidence 입력을 검증하고
같은 Store 트랜잭션에서 작업을 등록한다. 실제 입력 오류를 무시하거나 빈 입력으로
바꾸어 재시도하지 않는다. Queued/Running 및 실행 취소 진행 중의 입력은 마지막
worker 사용 종료까지 삭제 보호를 받는다. 등록 뒤 입력이 사라지면 해당 시도는
명시적으로 실패하며 다른 정상 대기 작업의 실행을 막지 않는다. 구형 서버 배포와
스킬 갱신은 구분한다. [입력 보호 계약](../../docs/recorded-decisions-and-input-lifetime-2026-10-24.md)을 따른다.

## 필요한 자료만 읽기

아래 상대 경로는 이 저장소 안에서 제공된다. 다른 환경으로 스킬만 옮겼다면 실제 MCP
스키마(CLI 전용 도구는 `spot-lab tool-schema`)를 확인하고, 필요한 문서/도구가 없으면 그 한계를 알린다.

- CLI 전용 도구: [policy_write](references/cli-policy_write.md), [preflight_backtest](references/cli-preflight_backtest.md), [plan_backtest](references/cli-plan_backtest.md), [paper_session_write](references/cli-paper_session_write.md), [collection_schedule](references/cli-collection_schedule.md).

- 요청 작성: [운영 가이드](../../docs/operator-guide.md), [plan-request 스키마](../../docs/schema/plan-request.json), [수집 예제](../../docs/examples/collect-h1.json), [전체 실험 예제](../../docs/examples/plan-h1.json).
- 사용자 정책: [정의 스키마](../../docs/schema/policy-definition.json), [EMA 교차 예제](../../docs/examples/policy-create-custom.json), [단타 Exit-First MTF 예제](../../docs/examples/policy-create-daytrader-rules.json). 예제는 전략 추천이 아니다.
- 정기 수집: [action 스키마](../../docs/schema/collection-schedule-action.json), [record 스키마](../../docs/schema/collection-schedule-record.json), [freshness 응답](../../docs/schema/collection-freshness.json).
- 실행 후 비교·파일 수신이 필요하면 [backcraft-results](../backcraft-results/SKILL.md)를 읽는다.
