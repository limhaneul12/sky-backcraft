# `paper_review_query` — CLI 사용법

`paper_review_query`는 저장된 모의투자(paper) 세션의 판단 하나를 복기한다(읽기 전용, 세션 상태를
바꾸지 않는다). 저장된 접두(prefix)를 고정해 같은 질문에 같은 답을 돌려주며, 결과는 모두 저장
시점의 사실이다. 먼저 MCP `paper_session_query`의 `review_events`로 고정 페이지를 읽어
`event_sequence`·`as_of_sequence`·`signal_id`를 얻고, 그 값으로 이 도구를 부른다. 세션 상태·목록·
원시 이벤트·요청 영수증은 MCP `paper_session_query`(`list`/`get`/`events`/`review_events`/`request`)가
맡는다. 이 도구의 action은 아래 여섯 개뿐이다.

공개 MCP 목록에는 없다. `spot-lab call paper_review_query --request <파일 | ->`로 실행한다.

## action 요약

| action | 필수 필드 | 내용 |
|---|---|---|
| `decision` | `selection` | 저장된 이벤트·신호·설정·정책 정의·원천 봉 영수증·데이터 품질을 한 번에 |
| `audit_rules` | `selection` | 저장된 스냅샷으로 RULES 정책 조건을 재구성해 기록과 대조 |
| `audit_indicators` | `selection`, `max_source_bars`(1~4,096) | 보관된 원천 봉으로 지표를 다시 계산해 기록과 대조 |
| `compare_contract` | `selection`, `contract` | 호출자가 기대한 기계 사실(정책 revision, 결정·실행 주기, 수집 주기, 자동화 위험 한도)과 저장 사실 비교 |
| `shadow` | `request` | 같은 저장 접두에서 후보 정책을 독립 재생해 기준(세션) 정책과 판단·체결 차이 비교 |
| `counterfactual` | `request` | 호출자가 선언한 진입 기회 시나리오를 가상 계좌로 평가 |

`selection` = `{session_id, event_sequence, as_of_sequence, signal_id}`.
- `as_of_sequence`: 고정할 저장 접두의 끝. `review_events` 응답 최상위 `as_of_sequence`를 그대로 쓴다.
- `event_sequence`: 볼 이벤트의 `sequence`. `signal_id`: 그 이벤트의 `signals[].signal_id`(신호가
  하나뿐이거나 없으면 `null`).

## 예제 0. 대상 고르기 (MCP에도 있는 `paper_session_query`)

```sh
echo '{"action":"review_events","session_id":"paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b","after_sequence":null,"as_of_sequence":null,"limit":3}' \
  | spot-lab call paper_session_query --request -
```

실제 응답(요약): `"as_of_sequence":8`, `page.total_count` 8, `page.next_cursor {"sequence":3}`,
`page.items[]`는 `{sequence, kind:"CANDLE_PROCESSED", candle, signals[], orders[], fills[], account_marks[]}`.
`sequence` 3의 신호: `signal_id` `signal-3b58e16c…`, `outcome` `NO_ACTION`, `reasons ["HOLD_STATE","NO_ACTION"]`.

## 예제 1. `decision`

```json
{"action":"decision",
 "selection":{"session_id":"paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b",
              "event_sequence":3,"as_of_sequence":8,
              "signal_id":"signal-3b58e16cadf88df7c06bedaf4a6031c52bde6deabf710d6af3934fd033b1cd3e"}}
```

```sh
spot-lab call paper_review_query --request decision.json
```

실제 응답의 최상위 키: `configuration`, `data_quality`, `event`, `non_entry_observations`,
`original_event_digest`, `policy`, `recorded_decision`, `schema_version`, `selected_signal_id`,
`selection`, `source_observations`. 주요 값(요약):

```json
{"recorded_decision":{"constrained_action":"HOLD","condition_trace_capture":"CAPTURED",
   "condition_trace":[{"ast_path":"builtin:entry:close_gt_prior_entry_high","engine_result":false,
     "evidence":{"comparison":"GT","kind":"COMPARISON","left":63443000.0,"right":63550000.0},"outcome":{"status":"FALSE"}}, "..."]},
 "non_entry_observations":{"saved_outcome":"NO_ACTION","saved_reasons":["HOLD_STATE","NO_ACTION"],
   "roles_not_declared":true,"causal_rejection_attribution_available":false,"state_before":"CASH"},
 "data_quality":{"condition_trace":"CAPTURED","source_provenance":"NOT_CAPTURED","realtime_tradable":null,
   "unavailable_reasons":["PROVIDER_FIRST_SEEN_NOT_REPORTED","PAPER_SCENARIO_DOES_NOT_ATTEST_LIVE_TRADEABILITY","SOURCE_PROVENANCE_NOT_CAPTURED"]}}
```

다음 단계: "왜 진입하지 않았나"는 `condition_trace`의 `evidence`(좌·우 값)로 설명한다.
`causal_rejection_attribution_available:false`면 어떤 조건이 결정적이었는지 단정하지 않는다.
`unavailable_reasons`는 "모름"이지 문제없음이 아니다.

## 예제 2. `audit_rules`와 `audit_indicators`

`decision`과 같은 `selection`에 `"action":"audit_rules"`, 또는 `"action":"audit_indicators"`와
`"max_source_bars":64`를 넣는다. 위 세션의 정책은 `BUILTIN` S2라 실제 결과는 둘 다
`"status":"UNSUPPORTED"`, `diagnostics:[{"code":"BUILTIN_POLICY_UNSUPPORTED","path":"policy.program"}]`였다
(`basis`는 각각 `RECONSTRUCTED_FROM_SAVED_SNAPSHOT`, `RECOMPUTED_FROM_RETAINED_SOURCE_BARS`).

단일 마켓 `RULES` 정책(`px`=close, `sma5`=sma(close,5))의 m1 세션에서 실제로 실행한 결과:

```json
{"action":"audit_indicators","max_source_bars":64,
 "selection":{"session_id":"paper-session-d12330c6c7322690955751b36337a3d24a91fa87adfe6c6c8fae1b1549e53f46",
              "event_sequence":2,"as_of_sequence":4,
              "signal_id":"signal-b5fdbfd99c9eda4466098b4765bc5e698a7b653f7386419e4d6b794fb39ad6a5"}}
```

응답 `report`: `{"kind":"SOURCE_INDICATOR_AUDIT","basis":"RECOMPUTED_FROM_RETAINED_SOURCE_BARS","status":"VERIFIED","diagnostics":[],"residuals":[{"path":"indicators.px","expected":63620000.0,"recomputed":63620000.0,"absolute_difference":0.0,"tolerance":0.006362000001000001},{"path":"indicators.sma5","expected":63613400.0,"recomputed":63613400.0,"absolute_difference":0.0,"tolerance":0.0063613400010000005}]}`.

같은 `selection`의 `audit_rules`는 `"status":"INSUFFICIENT_EVIDENCE"`, `diagnostics:[{"code":"MISSING_REQUIRED_EVIDENCE","path":"saved_decision_context"}]`였다.
상태값(`VERIFIED`, `UNSUPPORTED`, `INSUFFICIENT_EVIDENCE`, `CONTRADICTION` 등)을 그대로 보고하고,
`UNSUPPORTED`·`INSUFFICIENT_EVIDENCE`를 통과나 실패로 바꾸지 않는다. 외부 `source_market` 정책의 지표
대조는 `UNSUPPORTED`다.

## 예제 3. `compare_contract`

`observed`는 서버가 저장소에서 채우므로 빈 배열로 보낸다.

```json
{"action":"compare_contract",
 "selection":{"session_id":"paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b","event_sequence":3,"as_of_sequence":8,"signal_id":"signal-3b58e16cadf88df7c06bedaf4a6031c52bde6deabf710d6af3934fd033b1cd3e"},
 "contract":{"approval_evidence_origin":"CALLER_DECLARED",
   "expected":[
     {"kind":"POLICY_REVISION","reference":{"policy_id":"policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9","revision_id":"policy-revision-d473913dde6ecf79d024f4b17ccc89ad5a8e3c3a88652a1c8412dbfc56748d39","definition_digest":"939ad37d4df8322948b8a545c208e22c8b1339fbe0f759756524065a85d951fb"}},
     {"kind":"DECISION_INTERVAL","interval":"h1"}],
   "observed":[]}}
```

실제 응답의 `report`: `{"kind":"MACHINE_CONTRACT_COMPARISON","basis":"COMPARED_EXPLICIT_MACHINE_FACTS","status":"CONTRADICTION","diagnostics":[{"code":"MACHINE_FACT_MISMATCH","path":"decision_interval"}],"approval_evidence_origin":"CALLER_DECLARED",...}`
(세션은 `m1`인데 `h1`을 기대했다). `approval_evidence_origin`은 호출자 선언일 뿐 승인 사실로
기록되지 않는다. 사실 종류: `POLICY_REVISION`, `DECISION_INTERVAL`, `EXECUTION_INTERVAL`,
`COLLECTION_CADENCE`(`interval`, `cadence_seconds`), `AUTOMATION_RISK`(`policy`).

## 예제 4. `shadow`

`expected_session_sequence`는 직전 `paper_session_query` `get`의 `sequence`, `cutoff`는 그 마켓의
`last_finalized_candle_at`이다. 기준 정책은 세션 정책과 정확히 같아야 한다.

```json
{"action":"shadow","request":{
  "session_id":"paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b",
  "market":"KRW-BTC","expected_session_sequence":9,"cutoff":"2026-12-09T03:43:00Z",
  "expected_baseline_policy_ref":{"policy_id":"policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9","revision_id":"policy-revision-d473913dde6ecf79d024f4b17ccc89ad5a8e3c3a88652a1c8412dbfc56748d39","definition_digest":"939ad37d4df8322948b8a545c208e22c8b1339fbe0f759756524065a85d951fb"},
  "candidate_policy_ref":{"policy_id":"policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9","revision_id":"policy-revision-8aaa01cd7fc6a4d91b22fe258782bd1630da0b79d07cc3f2211bbd3caae8d9b1","definition_digest":"1c7964b654a330a4f98dad02e0903e444eaeb68b6c17b490eb57a2f71bf0ac50"}}}
```

실제 응답(요약): `"promotion_applied":false,"real_orders_emitted":0`,
`differences {"baseline_decisions":8,"candidate_decisions":0,"paired_decisions":0,"decision_disagreements":8,"equity_delta":"1771.5386142900000000","cumulative_fee_delta":"-499.710634290000",...}`,
`baseline.source` `OBSERVED_PERSISTED_PAPER`(체결 1건), `candidate.source` `INDEPENDENT_CANDIDATE_REPLAY`,
`decision_differences[]`는 결정 시각별 기준·후보 결과.

이 실행에서 후보는 결정을 하나도 만들지 않았다(`candidate_decisions:0`, `paired_decisions:0`).
이럴 때 `equity_delta`를 성과 차이로 해석하지 않는다. 짝지어진 결정이 충분할 때만 비교한다.
shadow는 세션 정책을 바꾸지 않고 주문도 만들지 않는다. 외부 `source_market` 정책은 거절된다.

## `counterfactual`

이 문서 작성 중에는 실행하지 않았다. 요청은 `{candidates:[1~32], variants:[1~8]}`이고 후보마다
`source_session_id`, `source_configuration`(세션 시작 설정), `source_event`(저장 이벤트 전체),
`source_signal_id`, `declaration`(`{"kind":"CALLER_DECLARED_SCENARIO", scenario_id, role:"ENTRY_OPPORTUNITY", declared_by, rationale}`),
`bars`(결정·실행 주기 완성 봉 전체, 후보당 최대 4,096개), `evidence`를 호출자가 모두 넣어야 한다.
변형(variant)은 `variant_id`, `policy`(동결 revision 전체), `initial_capital`, `capital_mode`, `risk`,
`costs`, `execution`, `decision_interval`, `execution_resolution`, `latency_ms`, `market_rules`,
`pit_policy`, `exit:{hold_decision_bars, valuation_bars_after_exit}`(각 최대 256)다. 원천 봉 객체를
도구로 그대로 얻는 경로를 이 문서에서 확인하지 못했으므로 예제를 싣지 않는다. 결과는 가상
독립 계좌의 가정 손익이며 실제 체결이 아니다.

## 자주 나는 오류

- `INVALID_CONFIG: paper review cursor exceeds saved sequence range`: `as_of_sequence`가 저장된 범위를
  넘었다. `review_events`의 `as_of_sequence`를 쓴다.
- `INVALID_CONFIG: source review limit must be in 1..=4096` (`code -32602`): `max_source_bars` 범위.
- `INVALID_CONFIG: paper comparison observed facts are resolved from storage; pass an empty observed array`.
- `{"code":-32602,"message":"missing field \`source_session_id\`"}`: counterfactual 후보 객체가 비었다.
- 이 도구에 `list`/`get`/`events` 같은 action은 없다. 그것들은 `paper_session_query`다.

## 스키마가 더 필요할 때

`spot-lab tool-schema paper_review_query --action <name>`: `decision` 865, `audit_rules` 868,
`audit_indicators` 925, `counterfactual` 877, `shadow` 1,909, `compare_contract` 4,552 bytes(전체 8,434).

## 안전 수칙

- 읽기 전용이다. 결과를 근거로 세션 정책을 바꾸거나 세션을 멈추는 일은 사용자 지시로 따로 한다.
- 모의 결과를 실계좌 성과로 보고하지 않는다. shadow·counterfactual은 가정 재생이다.
