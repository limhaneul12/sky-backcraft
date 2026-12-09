# `policy_write` — CLI 사용법

`policy_write`는 정책(quant policy)의 불변 revision을 만든다. `create`는 새 정책과 첫 revision,
`revise`는 기존 정책의 새 revision, `sweep`은 파라미터 후보마다 정책 하나씩을 만든다(쓰기).
`preflight`와 `compile_preview`는 아무것도 저장하지 않는다. 기존 revision은 지우거나 바꾸지
않는다. 응답의 `reference`(`{policy_id, revision_id, definition_digest}`)가 이후 `plan_backtest`의
`policy_selections`, `paper_session_write`의 `policy_ref`, `research_suite` 템플릿에 그대로
들어간다. 현재 head 조회는 MCP에도 있는 `policy_query`(`list`/`get`)로 한다.

공개 MCP 목록에는 없다. `spot-lab call policy_write --request <파일 | ->`로 실행한다
(SKILL.md의 "CLI로 실행하는 도구" 참고). 아래 ID·digest는 임시 서버에서 실제로 받은 값이며
자기 환경에서는 응답에 나온 값을 쓴다.

## action 요약

| action | 용도 | 필수 필드 | 참고 |
|---|---|---|---|
| `compile_preview` | 간결 DSL → 정규 `PolicyDefinition` 컴파일, warmup·경고 계산 | `spec` | 선택 `decision_interval`. 저장 없음 |
| `create` | 새 정책 + revision 1 | `request_id`, `definition` | 다른 필드를 넣으면 `unknown field` |
| `revise` | 새 revision 추가 | `request_id`, `policy_id`, `expected_parent_revision_id`, `definition` | 부모가 현재 head가 아니면 `CONFLICT` |
| `preflight` | 스윕 후보 수·규모 추정 | `request_id`, `family`, `template`, `mode` | 선택 `research`. 저장 없음 |
| `sweep` | 후보별 정책 생성 | `preflight`와 같음 | 서로 다른 후보 상한 32 |

- `request_id`는 멱등 키다. 같은 `request_id`·같은 내용은 같은 응답을 다시 돌려준다.
  내용을 바꾸면 새 `request_id`를 쓴다(같은 ID에 다른 내용은 `CONFLICT`).
- `definition.schema_version`은 `"1.0"`이다. `program.kind`는 `BUILTIN` 또는 `RULES`다.
- `BUILTIN` 전략: `S1`·`S5`·`S1_COVERAGE_CONTROL`(`state:{ema_length, vol_length, k}`),
  `S2`(`entry_length`, `exit_length`), `S3`(`rsi_length`, `trend_length`, `entry_threshold`,
  `exit_threshold`, `max_holding_bars`, `signal_expiry_bars`), `S4`(`state`, `target_annual_vol`,
  `vol_floor`, `rebalance_band`(decimal 문자열)), `BUY_AND_HOLD`(필드 없음).
- `RULES` 정의는 손으로 AST를 쓰지 말고 `compile_preview` 결과의 `definition`을 그대로 쓴다.
  `create`의 `definition_digest`는 `compile_preview`가 돌려준 `definition_digest`와 같다.
- 사용자가 만든 정책의 `family`는 응답에서 `OTHER`로 나온다. family는 분류용이다.

## 간결 DSL(`compile_preview`의 `spec`)

- `spec`: `name`(필수), `description`, `indicators:[{id, expr}]`, `states:[{id, initial, scope, next}]`,
  `rules:[{id, role?, when, target}]`(필수), `fallback`(필수), `signal_expiry`.
- 지표 `expr`: `close`, `open`, `high`, `low`, `volume`, `quote_turnover`(인자 없음),
  `sma|ema|rsi|sample_vol|annual_vol|z_score|roc|drawdown_from_high(close, N)`,
  `prior_high(N)`, `prior_low(N)`, `atr(N)`, `bollinger_upper|lower|bandwidth|percent_b(close, N, k)`,
  `macd_line(close, fast, slow)`, `macd_signal|macd_histogram(close, fast, slow, signal)`.
  계열 인자(`close` 등)는 생략할 수 있다. 키워드 인자 `interval=h4`(`m1/m5/m15/h1/h4/d1`)와
  `market=KRW-BTC`는 위치 인자 뒤에 둔다. 그 밖의 함수(예: `vwap`)는 거절된다.
- 규칙 식: 비교 `> >= < <= ==`, 논리 `and/or/not`(또는 `&& || !`), 산술 `+ - * /`,
  `min(a,b)`, `max(a,b)`, `abs(x)`, `clamp(x,lo,hi)`, `if(조건, a, b)`, `crosses_above(a,b)`,
  `crosses_below(a,b)`, 포지션 `position == LONG|CASH`, `in_position`, `is_long`, `is_cash`.
- 기본 피연산자(선언 없이 사용): `held_bars`, `held_seconds`, `actual_weight`, `actual_qty`,
  `entry_price`, `unrealized_return_bps`, `trailing_drawdown_bps`, `liquidation_net_return_bps`,
  `cost_return_bps`, `net_unrealized_return_bps`, `round_trip_cost_bps`, `bar_range_bps`,
  `close_location`, `seconds_since_last_fill`, `utc_hour`, `utc_minute` 등.
  가격(`close`)은 기본 피연산자가 아니므로 `{"id":"px","expr":"close"}`처럼 지표로 선언한다.
- `target`: `"hold"`(현재 실제 비중 유지) 또는 0~1 비중 식(`"1"`, `"0"`, `"0.5"`). 규칙은
  위에서부터 처음 참인 것이 선택된다. 청산 규칙을 진입 규칙보다 앞에 둔다.
- `states[].scope`: `GLOBAL`(기본, 실행 전체 유지) 또는 `EPISODE`(현금 상태·새 보유 시 `initial`로
  초기화). `next`는 숫자 식이다.
- `role`: `ENTRY`, `EXIT`, `FILTER`, `CLASSIFICATION`, `ENTRY_QUOTA`(`state < 양의 정수 상수` 형식만).
- `signal_expiry`: `{"kind":"END_OF_RANGE"}`(기본) 또는 `{"kind":"DECISION_BARS","bars":N}`.
- 한도: 식 하나당 8 KiB·토큰 512개, 중첩 깊이 12. 식별자는 영문자/`_`로 시작하는 1~64자이며
  예약어(`and`, `hold`, `position` 등)와 기본 피연산자 이름은 쓸 수 없다.

## 예제 1. `compile_preview` — 멀티 타임프레임·외부 마켓 지표

KRW-ETH h1 결정, KRW-BTC h4 추세 필터. 청산 규칙을 먼저 둔다.

```json
{
  "action": "compile_preview",
  "decision_interval": "h1",
  "spec": {
    "name": "ETH RSI dip with BTC trend filter",
    "description": "KRW-ETH h1 RSI 눌림 진입, KRW-BTC h4 EMA 추세 필터, 손절·시간 청산 우선",
    "indicators": [
      {"id": "rsi14", "expr": "rsi(close, 14)"},
      {"id": "ema20", "expr": "ema(close, 20)"},
      {"id": "px", "expr": "close"},
      {"id": "btc_close_h4", "expr": "close(interval=h4, market=KRW-BTC)"},
      {"id": "btc_ema20_h4", "expr": "ema(close, 20, interval=h4, market=KRW-BTC)"}
    ],
    "rules": [
      {"id": "stop_loss", "role": "EXIT", "when": "position == LONG and liquidation_net_return_bps <= -150", "target": "0"},
      {"id": "time_exit", "role": "EXIT", "when": "in_position and held_bars >= 48", "target": "0"},
      {"id": "take_profit", "role": "EXIT", "when": "in_position and px > ema20 and rsi14 > 65", "target": "0"},
      {"id": "entry", "role": "ENTRY", "when": "is_cash and btc_close_h4 > btc_ema20_h4 and rsi14 < 35", "target": "1"}
    ],
    "fallback": "hold"
  }
}
```

```sh
spot-lab call policy_write --request compile.json > compiled.json
```

응답(`definition` 생략):

```json
{"ast_metrics":{"indicator_count":5,"max_depth":3,"node_count":30,"rule_count":4,"state_count":0,"window_slots":54},
 "definition_digest":"f1d8e3098f0f09c5a0be2a71a6a779c716243664a07dff08f5b14f505175e046",
 "required_warmup":[{"source_interval":"h1","warmup_bars":20},
                    {"source_interval":"h4","source_market":"KRW-BTC","warmup_bars":20}],
 "static_warnings":[]}
```

`definition`의 외부 지표는 정규형으로 `{"id":"btc_ema20_h4","indicator":{"kind":"EMA","window":20},"source_interval":"h4","source_market":"KRW-BTC"}`가 된다.

다음 단계: `static_warnings`를 확인하고, `required_warmup`의 `(market, interval)`별 봉 수를 데이터
수집과 백테스트 warmup에 반영한다(h4 20봉은 h1 20봉이 아니다). 저장하려면 예제 2로 간다.

`states`·`ENTRY_QUOTA`·`signal_expiry`를 쓰는 다른 실행(`decision_interval:"m15"`)에서는
`static_warnings`에 `UNUSED_INDICATOR`(선언했지만 안 쓴 지표)와
`EXIT_SHADOWED_BY_EARLIER_RULE`(청산 규칙이 `position == CASH` 가드 없는 앞 규칙에 가려짐)이
실제로 나왔다. 경고는 저장을 막지 않지만 대부분 규칙 순서 오류다.

## 예제 2. `create` — `compile_preview` 결과를 저장

```sh
python3 -c 'import json,sys; d=json.load(open("compiled.json")); json.dump({"action":"create","request_id":"skill-pw-create-eth-rsi-001","definition":d["definition"]}, sys.stdout)' \
  | spot-lab call policy_write --request -
```

응답(요약):

```json
{"created_at":"2026-12-09T03:25:11.160Z","request_id":"skill-pw-create-eth-rsi-001",
 "snapshot":{"definition":{...},"family":"OTHER","origin":"USER","parent_revision_id":null,
   "reference":{"definition_digest":"f1d8e3098f0f09c5a0be2a71a6a779c716243664a07dff08f5b14f505175e046",
     "policy_id":"policy-350dc162a61670696c257558eaf824ed38a41ee114a0057db729aba01408c5b3",
     "revision_id":"policy-revision-b2ec492cc2f41cb5952f7358b26b62725018f18cb99f8a3127f381d0958634f6"},
   "revision_number":1}}
```

BUILTIN 정책은 정의를 직접 쓴다:

```json
{
  "action": "create",
  "request_id": "skill-pw-create-s2-001",
  "definition": {
    "schema_version": "1.0",
    "name": "S2 breakout 20/10",
    "description": "S2 돌파: 20봉 고점 돌파 진입, 10봉 저점 이탈 청산",
    "program": {"kind": "BUILTIN", "strategy": {"kind": "S2", "entry_length": 20, "exit_length": 10}}
  }
}
```

응답의 `snapshot.reference`: `policy_id` `policy-4de00c1b…`, `revision_id` `policy-revision-8aaa01cd…`, `revision_number` 1.

다음 단계: `snapshot.reference` 세 값을 그대로 보관한다. 백테스트는 `cli-plan_backtest.md`,
실시간 모의투자는 `cli-paper_session_write.md`로 간다.

## 예제 3. `revise` — 현재 head를 부모로 새 revision

먼저 MCP `policy_query`(`get`)로 현재 head의 `revision_id`와 전체 정의를 읽고, 정의 전체를 복사해
바꿀 부분만 고친다.

```json
{
  "action": "revise",
  "request_id": "skill-pw-revise-s2-002",
  "policy_id": "policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9",
  "expected_parent_revision_id": "policy-revision-8aaa01cd7fc6a4d91b22fe258782bd1630da0b79d07cc3f2211bbd3caae8d9b1",
  "definition": {
    "schema_version": "1.0",
    "name": "S2 breakout 30/10",
    "description": "S2 돌파: 30봉 고점 돌파 진입, 10봉 저점 이탈 청산",
    "program": {"kind": "BUILTIN", "strategy": {"kind": "S2", "entry_length": 30, "exit_length": 10}}
  }
}
```

응답(요약): `parent_revision_id` `policy-revision-8aaa01cd…`, `reference.revision_id`
`policy-revision-d473913dde6ecf79d024f4b17ccc89ad5a8e3c3a88652a1c8412dbfc56748d39`,
`definition_digest` `939ad37d4df8322948b8a545c208e22c8b1339fbe0f759756524065a85d951fb`,
`revision_number` 2. 같은 요청을 다시 보내면 같은 revision이 그대로 돌아온다(종료 코드 0).

## 예제 4. `preflight` → `sweep`

SweepValue는 숫자가 아니라 `{"integer":20}` 또는 `{"float":0.5}`다. `mode`는
`{"kind":"grid","axes":{...}}` 또는 `{"kind":"tuples","tuples":[{"entry_length":{"integer":20},"exit_length":{"integer":10}}]}`.

```json
{
  "action": "preflight",
  "request_id": "skill-pw-s2-preflight-001",
  "family": "S2",
  "template": {"kind": "S2", "entry_length": 20, "exit_length": 10},
  "mode": {"kind": "grid", "axes": {
    "entry_length": [{"integer": 20}, {"integer": 55}],
    "exit_length": [{"integer": 10}, {"integer": 20}]}}
}
```

응답: `{"candidate_count":4,"candidate_count_exact":true,"exact_tuple_count":4,"resource_admissible":true,"reject_reason":null,"estimated_event_count":0,...}`
(`research` 없이 호출하면 시장·fold·이벤트 추정은 0이다.)

생성까지 요청받았으면 `action`만 `"sweep"`으로, `request_id`를 새 값으로 바꿔 보낸다. 응답의
`plan.candidates[]`(파라미터·digest), `plan.duplicates_suppressed`, `revisions[].reference`가 나온다.
4개 후보가 각각 새 `policy_id`로 생성됐다. `revisions[].reference` 목록이 그대로
`research_suite` 템플릿의 `policy_selections`가 된다.

## 자주 나는 오류

오류는 stderr에 JSON으로 나오고 종료 코드는 1이다. `{"error":"CODE: ...","hint":{...}}`는 도구
오류, `{"code":-32602,"message":...}`는 요청이 스키마에 맞지 않아 실행 전에 거절된 경우다.

- `CONFLICT: policy head changed before revision` (`offending_field: expected_parent_revision_id`):
  다른 revision이 먼저 생겼다. `policy_query`(`get`)로 최신 head를 읽고, 바꾸려던 필드가 최신
  정의와 독립적인지 확인한 뒤 새 `request_id`로 다시 보낸다. 충돌하면 사용자에게 차이를 보인다.
- `CONFLICT: policy request id already has different normalized content`: 이미 쓴 `request_id`에
  다른 내용을 보냈다. 새 `request_id`를 쓴다.
- `unknown variant \`delete\`, expected one of \`create\`, \`revise\`, \`sweep\`, \`preflight\`, \`compile_preview\``:
  없는 action이다. 정책 삭제는 `resource_delete_preview`·`policy_delete_write` 경로다.
- `unknown field \`policy_id\`, expected \`request_id\` or \`definition\``: action에 없는 필드를 넣었다.
- `INVALID_CONFIG: rule:r:when: unknown identifier 'close' (declare it in indicators/states ...)`:
  가격도 지표로 선언해야 한다.
- `INVALID_CONFIG: indicator 'x' uses unknown indicator function 'vwap'`: 지원 함수 목록을 본다.
- `RESOURCE_LIMIT: sweep would produce 400 distinct-candidate upper bound; limit is 32`: `sweep`이
  거절됐다. 같은 요청의 `preflight`는 종료 코드 0으로 `resource_admissible:false`와 같은
  `reject_reason`을 돌려준다. 축을 줄이거나 `tuples`로 후보를 명시한다.
- `spot-lab: CONTRACT_PARSE: ...`: 요청 파일이 JSON이 아니다(서버에 보내기 전 로컬 오류).

## 스키마가 더 필요할 때

`spot-lab tool-schema policy_write --action <name>`. 측정 크기: 전체 39,712 bytes, `create` 21,753,
`revise` 21,801, `sweep` 17,312, `preflight` 17,283, `compile_preview` 4,136. `create`/`revise`
스키마의 대부분은 정규 AST(`BoolExpr`, `NumericExpr`)라서 `compile_preview`를 쓰면 읽을 필요가 없다.

## 안전 수칙

- 기존 revision과 그 revision을 쓴 실행은 바뀌지 않는다. 수정은 항상 새 revision이다.
- 정책 저장만 요청받았으면 수집·계획·실행으로 넘어가지 않는다.
- 사용자 정의 로직은 이 DSL로만 표현한다. Python/Rust/SQL 코드를 제출하지 않는다.
- 외부 `source_market` 지표를 쓰는 정책은 백테스트 데이터셋에 참조 마켓·주기의 평가 구간과
  warmup이 있어야 한다(없으면 `BLOCKED_DATA`). paper shadow 재생은 이런 정책을 거절한다.
