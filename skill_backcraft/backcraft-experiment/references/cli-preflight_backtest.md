# `preflight_backtest` — CLI 사용법

`preflight_backtest`는 `ExperimentSpec` 하나의 예상 이벤트 규모를 서버 한도와 비교한다. 순수
계산이며 데이터셋·정책·계획·작업을 읽거나 쓰지 않는다(읽기 전용). 그래서 데이터셋이나 정책
참조가 실제로 존재하는지는 검사하지 않는다. 계획 전에 크기만 가늠할 때 쓰고, 통과하면
`plan_backtest`(`cli-plan_backtest.md`)로 같은 `spec`을 제출한다.

공개 MCP 목록에는 없다. `spot-lab call preflight_backtest --request <파일 | ->`로 실행한다.
같은 계산을 하는 오프라인 명령 `spot-lab preflight --request <spec.json>`도 있다. 이 명령은
데이터 루트를 열지 않으므로 서버가 실행 중이어도 쓸 수 있다.

## 요청 형태

요청 본문이 곧 `ExperimentSpec`이다(`request_id`·`spec` 래퍼도, action도 없다). 필드 목록과
완전한 예는 `cli-plan_backtest.md`의 `spec` 부분을 그대로 쓴다.

## 예제

`cli-plan_backtest.md` 예제의 `spec` 객체만 `spec.json`으로 저장한다.

```sh
spot-lab call preflight_backtest --request spec.json --pretty
```

실제 응답:

```json
{
  "active_limits": {"collection_evaluation_days": 366, "collection_evaluation_seconds": 31622400,
                    "collection_rows": 200000, "model_events": 100000, "run_events": 400000},
  "exceeded_limits": [],
  "request_size": {"collection_rows": null, "evaluation_days": 14, "evaluation_seconds": 1209600,
                   "max_model_events": 4368, "model_count": 2, "run_events": 8736},
  "segment_mode_guidance": "Independent windows reset capital and policy state. Continuous segments carry both across boundaries. Internal segmentation does not raise the limits of a single run.",
  "within_limits": true
}
```

다음 단계: `within_limits:true`면 `plan_backtest`로 간다.

응답 필드:

| 필드 | 뜻 |
|---|---|
| `request_size.model_count` | 마켓 수 × 정책 선택 수 |
| `request_size.max_model_events` | 모델 하나의 최대 이벤트 수(한도 `model_events`) |
| `request_size.run_events` | 실행 전체 이벤트 수(한도 `run_events`) |
| `request_size.evaluation_days`/`evaluation_seconds` | 평가 범위 길이 |
| `request_size.collection_rows` | 수집 요청일 때만 값, 백테스트 명세는 `null` |
| `exceeded_limits[]` | `item`, `requested`, `allowed`, `excess`, `reduction_conditions` |

같은 명세에서 `markets`를 `["KRW-BTC","KRW-ETH"]`로 늘리면 실제로 `model_count` 4, `run_events` 17,472가
나왔다(`capital_mode:"SHARED_PORTFOLIO"`를 넣어도 이 계산은 같다).

## 서버 없이 같은 계산

```sh
spot-lab preflight --request spec.json
```

데이터 루트를 열지 않으므로 서버가 없어도, 서버가 루트를 소유하고 있어도 쓸 수 있다. 실제 출력은 위
예제와 같은 값을 들여쓴 JSON으로 출력하고 종료 코드 0이었다. 도움말 기준으로 이 명령에는 `--data-root` 인자가 없다.

## 한도를 넘는 경우

같은 `spec`을 `m1`/`m1`, 2026-01-01~2026-12-01로 바꾸면 종료 코드 0으로 다음을 돌려준다(요약):

```json
{"within_limits": false,
 "exceeded_limits": [
   {"item": "MODEL_EVENTS", "requested": 6252480, "allowed": 100000, "excess": 6152480,
    "reduction_conditions": ["shorten the evaluation range", "use coarser decision or execution intervals"]},
   {"item": "RUN_EVENTS", "requested": 12504960, "allowed": 400000, "excess": 12104960,
    "reduction_conditions": ["reduce markets or policy/strategy selections", "shorten the evaluation range", "use coarser decision or execution intervals"]}],
 "request_size": {"evaluation_days": 334, "model_count": 2, "max_model_events": 6252480, "run_events": 12504960}}
```

`requested`/`allowed`/`excess`와 `reduction_conditions`를 사용자에게 그대로 보여 주고, 기간 분할·
주기 변경·마켓 축소 중 무엇을 할지는 사용자 지시나 이미 합의한 범위로 정한다. 기간을 독립 run으로
나누면 각 run이 현금과 정책 상태를 새로 시작한다는 점(`segment_mode_guidance`)도 함께 전한다.

계획·실행 단계에서 이벤트 한도를 넘으면 오류 본문의 `hint.minimal_fix_hint`가 다음 문장으로
끝난다(소스의 문구다. 이 문서를 쓰는 동안 이 경로를 직접 재현하지는 못했다):
`validate sizing with \`preflight_backtest\` (\`spot-lab call preflight_backtest\` on the server's machine or from the desktop app) before submitting.`
MCP만 쓰는 에이전트도 이 도구를 CLI로 실행하라는 뜻이다.

## 자주 나는 오류

- `{"request_id":..., "spec":...}` 래퍼를 그대로 보내면 실행 전에 거절된다:
  `{"code":-32602,"message":"unknown field \`request_id\`, expected one of \`schema_version\`, \`dataset_ids\`, ...","tool":"preflight_backtest"}`.
  `spec` 내용만 보낸다.
- 필드를 빠뜨리거나 오타가 있으면 같은 `-32602` 형식으로 필드 이름이 나온다.
  `cli-plan_backtest.md`의 예제 `spec`에서 시작한다.

## 스키마가 더 필요할 때

`spot-lab tool-schema preflight_backtest` (14,900 bytes). action이 없는 도구다.
