# `portfolio_backtest` — CLI 사용법

`portfolio_backtest`는 하나의 공유 현금 풀로 여러 마켓을 함께 운용하는 공유자본 포트폴리오
백테스트를 실행하고(`create`, 쓰기: job과 portfolio run을 만든다) 그 결과를 조회한다
(`get`/`facts`/`list`). 입력은 `capital_mode:"SHARED_PORTFOLIO"`로 동결한 계획이다
(backcraft-experiment의 `references/cli-plan_backtest.md`). `create`는 job을 돌려주므로 MCP
`job_control`(`get`)로 terminal output의 `run_id`를 얻는다. 연구용 projection은 MCP `result_query`의
`portfolio_summary`·`portfolio_equity`·`portfolio_allocations`·`portfolio_contributions`·
`regime_timeline`·`regime_summary`로 읽는다.

공개 MCP 목록에는 없다. `spot-lab call portfolio_backtest --request <파일 | ->`로 실행한다.

## action 요약

| action | 필수 필드 | 내용 |
|---|---|---|
| `create` | `request` | 포트폴리오 실행 제출, job 반환 |
| `get` | `run_id` | 상태·합계(`totals`)·벤치마크(`benchmarks`) |
| `facts` | `run_id`, `kind`, `offset`, `limit` | `kind`: `intent`/`fill`/`rejection`/`mark`, `limit` 1~500 |
| `list` | `offset`, `limit` | portfolio run ID 목록 |

`create.request` 필드:

| 필드 | 내용 |
|---|---|
| `request_id` | 멱등 키 |
| `plan_id`, `input_digest` | `plan_backtest` 응답 값 그대로 |
| `portfolio.initial_cash` | decimal 문자열 |
| `portfolio.assets[]` | `{market, max_weight}`. 계획의 마켓과 같아야 하고 마켓당 admitted 전략이 정확히 하나 |
| `portfolio.risk` | `max_gross_exposure`, `min_cash_weight`, `drawdown_stop`(0이면 끔). gross + 최소 현금 ≤ 1 |
| `portfolio.arbitration` | `PRIORITY`(선언 순서), `PRO_RATA`, `SCORE_RANKED` |
| `regime` (선택) | `{classifier, rules}` |
| `split_at_utc` (선택) | 공유 `decision_interval` 격자의 내부 close. 같은 run에서 현금·의도·상태를 이어 두 구간으로 실행 |

- 마켓 최대 3개, run 이벤트 최대 100,000(`contracts/portfolio.rs`).
- 계획 제약: `latency_ms` 0, 수동 체결(`PASSIVE_BUY`/`PASSIVE_LIMIT`) 불가. `protection`은 지원.
- `regime.classifier`: `revision`(1~64자), `sma_long`, `sma_short`, `sma_mid`, `slope_lookback`,
  `vol_lookback`, `atr_lookback`(각 2~5,000), 선택 `high_vol_annualized`/`low_vol_annualized`.
  순서 조건은 **`sma_long ≥ sma_short ≥ sma_mid`**다. 이름과 달리 `sma_mid`가 가장 짧은 창이다
  (내장 대시보드 분류기: long 30, short 20, mid 10).
- `regime.rules`: `trend_up`, `trend_down`, `chop`, `unknown` 각각 `{"kind":"ENABLED"}`,
  `{"kind":"DISABLED"}`, `{"kind":"REDUCED_EXPOSURE","max_weight":"0.2"}` 또는 `ADAPTIVE_V1`
  (`entry`, `position`, `risk_budget`, `hysteresis_bars`, `min_dwell_bars`). warmup 미완 구간은
  `unknown` 규칙을 따른다.

## 예제 1. 공유자본 계획 → `create`

계획: `cli-plan_backtest.md`의 `spec`에서 `"markets":["KRW-BTC","KRW-ETH"]`,
`"capital_mode":"SHARED_PORTFOLIO"`, `policy_selections`를 S2 정책 하나로 바꿔 `plan_backtest`에
제출했다. 실제 응답: `id` `plan-b316c6284031abf77a9f62c5cff73693b232b602706ab049f98aa967e918f193`,
`input_digest` `c3b5f443c89a8522b326b9664d9c6cf2ad90c2003d603b09050f35c3962dc794`, 두 마켓 모두 `ELIGIBLE`.

```json
{
  "action": "create",
  "request": {
    "request_id": "skill-portfolio-btc-eth-001",
    "plan_id": "plan-b316c6284031abf77a9f62c5cff73693b232b602706ab049f98aa967e918f193",
    "input_digest": "c3b5f443c89a8522b326b9664d9c6cf2ad90c2003d603b09050f35c3962dc794",
    "portfolio": {
      "initial_cash": "10000000",
      "assets": [
        {"market": "KRW-BTC", "max_weight": "0.6"},
        {"market": "KRW-ETH", "max_weight": "0.4"}
      ],
      "risk": {"max_gross_exposure": "0.9", "min_cash_weight": "0.1", "drawdown_stop": "0.2"},
      "arbitration": "PRIORITY"
    },
    "regime": {
      "classifier": {
        "revision": "skill-example-regime-v1",
        "sma_long": 48, "sma_short": 24, "sma_mid": 12,
        "slope_lookback": 3, "vol_lookback": 24, "atr_lookback": 14,
        "high_vol_annualized": null, "low_vol_annualized": null
      },
      "rules": {
        "trend_up": {"kind": "ENABLED"},
        "trend_down": {"kind": "DISABLED"},
        "chop": {"kind": "REDUCED_EXPOSURE", "max_weight": "0.2"},
        "unknown": {"kind": "DISABLED"}
      }
    }
  }
}
```

```sh
spot-lab call portfolio_backtest --request portfolio.json
```

응답은 job이다(래퍼 없음): `{"id":"job-21bd4dcc9aeb9c87453604b0e293e8fbda8b2aab0b5da559f799aa5f813caba8","payload":{"kind":"PORTFOLIO_BACKTEST",...},"attempts":[{"state":{"state":"QUEUED",...}}],...}`.

```sh
echo '{"action":"get","job_id":"job-21bd4dcc9aeb9c87453604b0e293e8fbda8b2aab0b5da559f799aa5f813caba8"}' \
  | spot-lab call job_control --request -
```

terminal 상태(실제): `{"state":"COMPLETED","output":{"kind":"PORTFOLIO","run_id":"run-00047cfe8f5a0d0a13fc9661608c3dd74a77d2960ab0f95a26c5143dcd4855b0"}}`.

## 예제 2. `get`

```sh
echo '{"action":"get","run_id":"run-00047cfe8f5a0d0a13fc9661608c3dd74a77d2960ab0f95a26c5143dcd4855b0"}' \
  | spot-lab call portfolio_backtest --request -
```

실제 응답(요약):

```json
{"status":"completed","fact_count":577,"error":null,
 "totals":{"terminal_equity":"9463588.30335254168200000000","total_return":"-0.05364116966474583180",
   "max_drawdown":"0.0639978976745375724635431869","turnover":"6.9736332816156636",
   "total_fees":"34868.16640807831800000000","price_cost_drag":"9038.1739793800000000",
   "exposure_seconds":327600,"rejected_signals":97,
   "rejection_reasons":{"ASSET_WEIGHT_CAP":53,"GROSS_EXPOSURE_CAP":40,"MIN_NOTIONAL":4}},
 "benchmarks":[{"kind":"CASH","market":null,"total_return":"0","max_drawdown":"0","terminal_equity":"10000000"},
   {"kind":"BUY_AND_HOLD","market":"KRW-BTC","total_return":"-0.2330689663409856429612288287",...},
   {"kind":"BUY_AND_HOLD","market":"KRW-ETH","total_return":"-0.1630295250320924261874197689",...},
   {"kind":"STATIC_ALLOCATION","market":null,"total_return":"-0.1980492456865390345743242988",...}]}
```

다음 단계: 수익률 하나로 판단하지 않는다. MDD, turnover, 거절 이유 분포, 벤치마크 대비 차이를
함께 본다. 거절된 신호는 실패가 아니라 자본 제약의 기록이다.

## 예제 3. `facts`와 `list`

```sh
echo '{"action":"facts","run_id":"run-00047cfe8f5a0d0a13fc9661608c3dd74a77d2960ab0f95a26c5143dcd4855b0","kind":"rejection","offset":0,"limit":2}' \
  | spot-lab call portfolio_backtest --request -
```

실제 응답: `[{"decision_time":"2026-11-26T02:00:00Z","event_seq":55,"market":"KRW-BTC","reason":"ASSET_WEIGHT_CAP","requested_notional":"3995800.45769997769600000000","side":"BUY","target_weight":"1"}, {...}]`
(배열만 돌려준다. 다음 페이지는 `offset`을 늘려 읽고 빈 배열이면 끝이다.)

`{"action":"list","offset":0,"limit":5}` → `["run-00047cfe8f5a…"]`. 일반 runs 이력에서 안 보이는
공유 실행은 여기서 찾는다.

## 자주 나는 오류

- `INVALID_CONFIG: classifier requires sma_long >= sma_short >= sma_mid`: 위의 순서 조건을 본다.
- `INVALID_CONFIG: max_gross_exposure plus min_cash_weight must not exceed one`.
- `INPUT_HASH_MISMATCH: submitted plan digest mismatch` (`offending_field: input_digest`): 계획 응답 값을 그대로 쓴다.
- 독립 모델 계획을 넣으면 `create`는 성공하지만 job이 `FAILED`로 끝난다:
  `INVALID_CONFIG: the portfolio runner requires SHARED_PORTFOLIO capital mode on the frozen plan`.
  제출 성공을 완료로 보지 말고 `job_control`(`get`)로 확인한다.
- `INVALID_CONFIG: portfolio fact page must be in 1..=500`.

## 스키마가 더 필요할 때

`spot-lab tool-schema portfolio_backtest --action create` (8,502 bytes). 전체 9,575 bytes.

## 안전 수칙

- 모의 실행이다. 독립 모델 결과를 합쳐 공유 포트폴리오 수익률로 보고하지 않는다.
- 사용자가 동결한 regime 게이트와 분류기 파라미터를 임의로 바꾸지 않는다. 분류기 파라미터 전체가
  identity에 들어가므로 `revision` 문자열만 같다고 같은 분류로 보지 않는다.
