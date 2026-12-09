# `research_suite` — CLI 사용법

`research_suite`는 여러 정책 revision(후보)을 같은 템플릿·비용 시나리오로 묶어 batch 또는
walk-forward 연구를 계획하고(`plan`, 저장 없음) 실행한다(`create`, 쓰기: 지속 suite와 계획·run을
만든다). walk-forward는 fold마다 선택 구간(selection)에서 승자를 정하고 그 승자만 평가 구간
(evaluation)에서 실행한다. 진행·결과는 `get`/`cases`/`comparisons`로 읽고 `pause`/`resume`으로
멈추거나 잇는다.

선행 조건: 후보 정책 참조(`policy_write` `sweep`의 `revisions[].reference` 또는 `create`/`revise`
응답), 데이터셋 ID. 템플릿은 `plan_backtest`의 `ExperimentSpec`과 같은 형식이다(backcraft-experiment의
`references/cli-plan_backtest.md`). 결과 run은 MCP `result_query`·`export_report`로 이어서 본다.

공개 MCP 목록에는 없다. `spot-lab call research_suite --request <파일 | ->`로 실행한다.

## action 요약

| action | 필수 필드 | 내용 |
|---|---|---|
| `plan` | `request` | 규모·한도 판정. 아무것도 만들지 않는다 |
| `create` | `request` | suite 생성과 실행 시작. 같은 `request_id`는 같은 suite |
| `get` | `suite_id` | 요약: `status`, `completed_runs`/`planned_runs`, `selected_folds`, `winner_consistency_ratio` |
| `list` | `offset`, `limit` | suite 목록 |
| `cases` | `suite_id`, `offset`, `limit` | 개별 run(case): `phase`, `fold_index`, `scenario_index`, `plan_id`, `run_id`, `status` |
| `comparisons` | `suite_id`, `offset`, `limit` | fold·시나리오·후보별 `net_pnl`, `max_drawdown`, `turnover`, `cumulative_fees` |
| `pause` / `resume` | `suite_id` | 진행 중 suite만 |

`request` = `{request_id, template, design, cost_sweep}`.

- `template`: v3 `ExperimentSpec`만 받는다(`schema_version:"3.0"`, `strategies:[]`,
  `policy_selections:[후보들]`, `pit_policy:"STRICT_PIT"`, `causal_execution:"DECLARED_POLICY_WARMUP"`).
- `design`: `{"kind":"batch"}` 또는 `{"kind":"walk_forward","selection_bars":N,"evaluation_bars":N,"step_bars":N,"embargo_bars":N}`
  (단위는 결정 주기 봉).
- `cost_sweep`: `{"fee_bps":["5","10"],"slippage_bps":["2"]}`. 시나리오 수 = 두 배열 길이의 곱.
  각 시나리오는 템플릿 `costs`의 매수·매도·maker 수수료와 슬리피지를 바꾼다.
- 한도(`contracts/research.rs`): runs 64, comparison cells 256, folds 12, 시나리오 4, 활성 suite 8,
  페이지 `limit` 1~100. 템플릿에 `costs.dynamic`이 있으면 cost sweep과 함께 쓸 수 없다.

## 예제 1. `plan` (walk-forward)

`template`은 `cli-plan_backtest.md` 예제의 `spec` 전체를 그대로 넣는다(여기서는 생략 표시).

```json
{
  "action": "plan",
  "request": {
    "request_id": "skill-suite-walk-001",
    "template": { "...": "cli-plan_backtest.md의 spec 전체" },
    "design": {"kind": "walk_forward", "selection_bars": 96, "evaluation_bars": 48, "step_bars": 144, "embargo_bars": 0},
    "cost_sweep": {"fee_bps": ["5", "10"], "slippage_bps": ["2"]}
  }
}
```

```sh
spot-lab call research_suite --request suite-plan.json --pretty
```

실제 응답:

```json
{"admission":{"result":"admitted"},"candidates":2,"markets":1,"folds":2,"cost_scenarios":2,
 "planned_runs":8,"comparison_cells":12,"estimated_model_events":4368,"estimated_run_events":12480,
 "estimated_storage_bytes":4992000,"suggestions":[],
 "notes":["planner is read-only; create additionally checks policy revisions exist and stay unchanged"]}
```

다음 단계: 계획만 요청받았으면 여기서 보고한다. 실행도 요청받았으면 `"action":"create"`로 같은
`request`를 보낸다.

## 예제 2. `create` → `get`

```sh
sed 's/"action": "plan"/"action": "create"/' suite-plan.json > suite-create.json
spot-lab call research_suite --request suite-create.json
```

응답에는 `id`(`suite-1c0866f9e9ba4cd9061fe0a0a04566b1c5cbd3028aaf1db713b338aa70892a74`),
`input_digest`, `candidate_refs`, `cost_scenarios`(각 `assumption_label`에 `research_suite fee_bps=5 slippage_bps=2; …`가
붙는다), `completed_runs:0`, `planned_runs:8`이 있다. 같은 `request`를 다시 보내면 같은 `id`가 돌아온다.

진행은 몇 초 간격으로 `get`을 호출해 확인한다:

```sh
echo '{"action":"get","suite_id":"suite-1c0866f9e9ba4cd9061fe0a0a04566b1c5cbd3028aaf1db713b338aa70892a74"}' \
  | spot-lab call research_suite --request -
```

완료 응답(요약):

```json
{"status":"completed","completed_runs":8,"planned_runs":8,"blocked_or_failed_runs":0,"failure":null,
 "winner_consistency_ratio":1.0,
 "selected_folds":[{"index":0,"selection_range":{"start":"2026-11-24T00:00:00Z","end":"2026-11-28T00:00:00Z"},
                    "evaluation_range":{"start":"2026-11-28T00:00:00Z","end":"2026-11-30T00:00:00Z"},
                    "winner":{"policy_id":"policy-350dc162…","revision_id":"policy-revision-b2ec492c…","definition_digest":"f1d8e309…"},
                    "unavailable_candidates":[]}, {"index":1, "...": "..."}]}
```

## 예제 3. `cases`와 `comparisons`

```sh
echo '{"action":"comparisons","suite_id":"suite-1c0866f9e9ba4cd9061fe0a0a04566b1c5cbd3028aaf1db713b338aa70892a74","offset":0,"limit":1}' \
  | spot-lab call research_suite --request -
```

실제 응답(요약): `"total_count":12,"next_offset":1`, `records[0]`:
`{"phase":"selection","fold_index":0,"scenario_index":0,"range":{...},"costs":{...},"comparison":{"market":"KRW-ETH","run_id":"run-32b6509e…","policy_ref":{...},"status":"COMPLETED","initial_equity":"10000000","final_equity":"10019640.07004045454900000000","net_pnl":"19640.07004045454900000000","cumulative_fees":"4997.50124264345100000000","net_return":{"value":0.0019640070040454205,"null_reason":null},"max_drawdown":{"value":0.009259259246871454,"null_reason":null},"turnover":{"value":0.9991940552490611,"null_reason":null},"closed_episodes":0,"semantic_digest":"…","causal_input_digest":"…"}}`

`cases`(`limit` 2)는 `records[]`에 `id`(`suite-case-…`), `phase`, `fold_index`, `scenario_index`,
`plan_id`, `run_id`, `job_id`, `status`를 주고 `next_offset` 2를 돌려준다. `next_offset`이 `null`이
될 때까지 이어 읽는다. 한 페이지로 전체를 추정하지 않는다.

다음 단계: run 단위 세부는 MCP `result_query`(`summary`, `diagnostic_digest`)로 읽는다. 여러 후보를
시도했으면 `diagnostic_digest`에 누적 시도 수(`trial_count`)를 넣어 `dsr`·`overfit_risk`를 본다.

## 예제 4. `pause` / `resume`

```sh
echo '{"action":"pause","suite_id":"suite-b8a6985fc59f3b8b9635a5bac857696b6f19c2d79198a96118e7016b834022d7"}' \
  | spot-lab call research_suite --request -
```

막 만든 batch suite(시나리오 4개)에서 실제 응답은 `"status":"paused","completed_runs":0,"planned_runs":4`였고,
같은 형식의 `resume`은 `"status":"running"`을 돌려줬다. 저장소의 E2E 검사는 멈춘 suite가 서버
재시작 뒤에도 멈춘 상태로 남고 재개 후 완료된 case를 다시 실행하지 않는 것을 확인한다.

## 계획이 거절될 때

`plan`은 거절도 종료 코드 0으로 돌려준다. 시나리오 5개, 짧은 fold로 바꾼 실제 응답(요약):

```json
{"admission":{"result":"rejected","violations":[
   {"item":"suite_scenarios","requested":5,"allowed":4},
   {"item":"suite_folds","requested":26,"allowed":12},
   {"item":"suite_runs","requested":260,"allowed":64},
   {"item":"suite_cells","requested":390,"allowed":256}]},
 "suggestions":["reduce the cost sweep to fee_bps x slippage_bps <= 4 scenarios",
   "warning: splitting cost scenarios changes per-candidate selection aggregates",
   "increase step_bars so fewer folds cover the evaluation range",
   "warning: changing folds changes the out-of-sample partition; keep fold windows fixed once selected", "..."]}
```

숫자와 `suggestions`의 warning을 그대로 사용자에게 전한다. 마켓 분할은 선택 의미를 보존하지만
후보 분할·시나리오 축소는 선택 집계를 바꾼다. 같은 요청을 `create`로 보내면
`RESOURCE_LIMIT: suite scenario count 5 exceeds 4`(`code -32602`)로 거절된다.

## 자주 나는 오류

- `CONFLICT: completed suite cannot pause`: 이미 끝난 suite다. 힌트의 `policy_query` 문구는 무시한다.
- `INVALID_CONFIG: unknown research suite`: `suite_id`가 없다. `list`로 찾는다.
- `INVALID_CONFIG: research page limit must be in 1..=100` (`code -32602`).
- `RESOURCE_LIMIT: suite scenario count 5 exceeds 4` (`code -32602`): 먼저 `plan`으로 확인한다.

## 스키마가 더 필요할 때

`spot-lab tool-schema research_suite --action plan` (15,414 bytes; `create` 15,350). 조회 action은
각각 0.5 KB 안팎, 전체 17,277 bytes.

## 안전 수칙

- 모든 run은 업비트 공개 데이터 기반 모의 실행이다.
- 승자가 확정된 fold의 평가는 승자를 바꾸지 않는다. 결과가 마음에 들지 않는다고 fold나 후보를
  바꿔 다시 돌리면 연구 의미가 달라지므로 사용자 지시가 있을 때만 새 요청으로 남긴다.
