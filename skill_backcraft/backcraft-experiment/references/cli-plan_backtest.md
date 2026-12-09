# `plan_backtest` — CLI 사용법

`plan_backtest`는 `ExperimentSpec`(실험 명세)을 받아 데이터셋·정책 revision·가정을 해석하고 불변
계획(plan)으로 동결한다(쓰기: 계획 행을 저장한다). 응답의 `id`(plan ID)와 `input_digest`가 실행의
입력이다. 독립 모델 계획은 MCP에도 있는 `run_backtests`로 실행하고 `job_control`(`get`)로
terminal 상태를 확인한다. `capital_mode:"SHARED_PORTFOLIO"` 계획은 `portfolio_backtest`
(backcraft-research의 `references/cli-portfolio_backtest.md`)로 실행한다. 규모만 먼저 보려면
`preflight_backtest`(`cli-preflight_backtest.md`)를 쓴다.

선행 조건: MCP `dataset_query` 또는 `collect_data`의 terminal output에서 얻은 `dataset_id`,
`policy_write`/`policy_query`에서 얻은 정책 참조 `{policy_id, revision_id, definition_digest}`.

공개 MCP 목록에는 없다. `spot-lab call plan_backtest --request <파일 | ->`로 실행한다.

## 요청 형태

`{"request_id": "...", "spec": <ExperimentSpec>}`. action 필드는 없다.

| 필드(`spec`) | 내용 | 주의 |
|---|---|---|
| `schema_version` | 새 실험은 `"3.0"` | v1/v2 재현은 원래 계약 유지 |
| `dataset_ids` | 사용할 데이터셋 ID 목록 | 외부 `source_market`의 참조 마켓·주기도 포함 |
| `markets` | 예: `["KRW-ETH"]` | |
| `range` | `{start, end}` UTC, `[start, end)` | |
| `strategies` | v3에서는 `[]` | |
| `policy_selections` | 정책 참조 배열 | 세 값을 모두 정확히 |
| `causal_execution` | `"DECLARED_POLICY_WARMUP"` | v3 정책 warmup 사용 시 |
| `decision_interval`, `execution_resolution` | `m1/m5/m15/h1/h4/d1` | |
| `latency_ms` | 정수 | 공유자본은 0만 |
| `initial_cash` | decimal 문자열 | |
| `costs` | `buy_fee_bps`, `sell_fee_bps`, `maker_fee_bps`, `half_spread_bps`, `slippage_bps`, `impact_bps`(문자열), `assumption_label` | 선택 `dynamic` |
| `execution` | `{"kind":"NEXT_BAR_OPEN","participation_cap":"0.01"}` 등 | `PASSIVE_BUY`, `PASSIVE_LIMIT` |
| `market_rules` | `id`, `provenance`(`EXPLICIT_SCENARIO`/`VERIFIED_HISTORICAL`), `valid_range`, `observed_at`, `source_refs`, `assumption_label`, `min_notional`, `quantity_step`, `ticks` | 선택 `market_rules_history` |
| `terminal_policy` | `MARK_TO_MARKET` 또는 `LIQUIDATE_SCENARIO` | |
| `pit_policy` | `"STRICT_PIT"` | |
| `evidence_snapshot_id`, `evidence_unavailable` | `null`, `"CASH_WITH_MATCHED_CONTROL"` | |
| `report_clock` | `{"timezone":"UTC","min_annualization_days":1,"risk_free_annual":0.0}` | |
| `seed` | 정수 | |
| `capital_mode` (선택) | `INDEPENDENT_MODELS`(기본) 또는 `SHARED_PORTFOLIO` | |
| `protection` (선택) | `hard_stop_loss_bps`, `take_profit_bps`, `trailing_stop_bps`(정수), `intrabar_path`(`PESSIMISTIC_FIRST`/`ADAPTIVE_OPEN_PROXIMITY`) | |

- 금액·수수료·비중은 decimal 문자열이다. 시각은 UTC RFC 3339(`Z`)다.
- `request_id`가 같고 내용이 다르면 `CONFLICT`다. 내용을 바꾸면 새 `request_id`를 쓴다.
- 서버 한도(`active_limits`): 모델 이벤트 100,000, run 이벤트 400,000, 수집 평가 366일.

## 예제 — 독립 모델 계획 동결 → 실행

`plan.json`:

```json
{
  "request_id": "skill-plan-eth-h1-001",
  "spec": {
    "schema_version": "3.0",
    "dataset_ids": ["dataset-586e460f675b0bb588cd36545f14c2c278d104af475a6533abb9972ea6ad9bfa"],
    "markets": ["KRW-ETH"],
    "range": {"start": "2026-11-24T00:00:00Z", "end": "2026-12-08T00:00:00Z"},
    "strategies": [],
    "policy_selections": [
      {"policy_id": "policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9",
       "revision_id": "policy-revision-d473913dde6ecf79d024f4b17ccc89ad5a8e3c3a88652a1c8412dbfc56748d39",
       "definition_digest": "939ad37d4df8322948b8a545c208e22c8b1339fbe0f759756524065a85d951fb"},
      {"policy_id": "policy-350dc162a61670696c257558eaf824ed38a41ee114a0057db729aba01408c5b3",
       "revision_id": "policy-revision-b2ec492cc2f41cb5952f7358b26b62725018f18cb99f8a3127f381d0958634f6",
       "definition_digest": "f1d8e3098f0f09c5a0be2a71a6a779c716243664a07dff08f5b14f505175e046"}
    ],
    "causal_execution": "DECLARED_POLICY_WARMUP",
    "decision_interval": "h1",
    "execution_resolution": "h1",
    "latency_ms": 0,
    "initial_cash": "10000000",
    "costs": {
      "buy_fee_bps": "5", "sell_fee_bps": "5", "maker_fee_bps": "5",
      "half_spread_bps": "0", "slippage_bps": "2", "impact_bps": "0",
      "assumption_label": "예시 시나리오: 수수료 5bp, 슬리피지 2bp 가정"
    },
    "execution": {"kind": "NEXT_BAR_OPEN", "participation_cap": "0.01"},
    "market_rules": {
      "id": "skill-example-explicit-rules",
      "provenance": "EXPLICIT_SCENARIO",
      "valid_range": {"start": "2026-11-24T00:00:00Z", "end": "2026-12-08T00:00:00Z"},
      "observed_at": "2026-12-08T00:00:00Z",
      "source_refs": ["https://docs.upbit.com/kr/docs/krw-market-info"],
      "assumption_label": "예시 시나리오: 최소주문 5000 KRW, 단일 호가단위 가정",
      "min_notional": "5000",
      "quantity_step": "0.00000001",
      "ticks": [{"lower_bound": "0", "tick": "0.00000001"}]
    },
    "terminal_policy": "MARK_TO_MARKET",
    "evidence_snapshot_id": null,
    "pit_policy": "STRICT_PIT",
    "evidence_unavailable": "CASH_WITH_MATCHED_CONTROL",
    "report_clock": {"timezone": "UTC", "min_annualization_days": 1, "risk_free_annual": 0.0},
    "seed": 20261209
  }
}
```

두 번째 정책은 KRW-BTC h4 지표를 참조한다. 데이터셋은 KRW-BTC·KRW-ETH h1(warmup 200봉)을
함께 담고 있어 h4는 h1에서 집계된다.

```sh
spot-lab call plan_backtest --request plan.json > plan-out.json
```

응답(요약, `spec`·`policy_revisions` 생략):

```json
{"id":"plan-df1415f7700bdaeb8cb48665812dd199207a609f5897eca0cec122e538387909",
 "input_digest":"b5d376ae23e97c25e27719b5dcf3e346758d0897f8b8d2f629acbd58cef34dd1",
 "admissions":[{"market":"KRW-ETH","model_id":"model-8a73…","policy_ref":{...},"reasons":[],"status":"ELIGIBLE","strategy":"OTHER"},
               {"market":"KRW-ETH","model_id":"model-b99b…","policy_ref":{...},"reasons":[],"status":"ELIGIBLE","strategy":"OTHER"}],
 "estimated_events":8736,
 "request_size":{"evaluation_days":14,"max_model_events":4368,"model_count":2,"run_events":8736,"collection_rows":null,"evaluation_seconds":1209600},
 "warnings":["HISTORICAL_REPLAY / BAR_CLOSE_ASSUMED; all fills are SIMULATED_ONLY",
             "independent cash account for each asset-strategy; not a shared-capital portfolio",
             "UNVERIFIED_HISTORICAL_RULES: explicit rule scenario, not verified historical rules"]}
```

다음 단계: `admissions[].status`가 모두 `ELIGIBLE`인지 보고 `warnings`를 사용자에게 전한다.
그다음 MCP 또는 CLI로 실행한다:

```sh
echo '{"request_id":"skill-run-eth-h1-001","plan_id":"plan-df1415f7700bdaeb8cb48665812dd199207a609f5897eca0cec122e538387909","input_digest":"b5d376ae23e97c25e27719b5dcf3e346758d0897f8b8d2f629acbd58cef34dd1"}' \
  | spot-lab call run_backtests --request -
echo '{"action":"get","job_id":"job-c2130267a4f4925505e86fe10bf59aaa92a7ddae67673a85e253639e19a67915"}' \
  | spot-lab call job_control --request -
```

실제 terminal 상태: `{"state":"COMPLETED","output":{"kind":"RUN","run_id":"run-607d156c…","completed_models":2,"blocked_models":0}}`.
결과 조회는 backcraft-results 스킬로 간다.

## 계획은 성공했지만 실행할 수 없는 경우

데이터가 부족해도 `plan_backtest`는 종료 코드 0으로 계획을 저장하고, 해당 모델을
`"status":"BLOCKED_DATA"`로 표시한다. 실제 응답 예:

- 범위가 데이터셋 끝을 넘음: `"BLOCKED_DATA[DATA_GAP]: market=KRW-ETH interval=H1 window=[2026-11-29T17:00:00Z..2026-12-12T00:00:00Z) - H1 source window for KRW-ETH is incomplete, duplicated or misaligned"`
- 결정 주기보다 거친 데이터만 있음: `"BLOCKED_DATA[DATA_GAP]: ... interval=M1 ... - no native M1 or divisible finer observations for KRW-ETH"`
- 외부 마켓 warmup 부족: `"BLOCKED_DATA[INSUFFICIENT_WARMUP]: market=KRW-BTC interval=H4 ... - source window starts after the declared warmup boundary"`

`admissions[].reasons`를 읽고 데이터를 더 수집하거나 범위를 사용자와 다시 정한다. 차단 모델을
임의로 빼지 않는다. 가격을 보간하거나 기간을 몰래 줄이지 않는다.

## 자주 나는 오류

- `INVALID_CONFIG: unknown dataset dataset-0000…`: 없는 `dataset_id`다. `dataset_query`(`list`)로 다시 찾는다.
- `CONFLICT: plan or request identity already has different content`: 같은 `request_id`로 다른
  `spec`을 보냈다. 새 `request_id`를 쓴다. 이 오류의 `minimal_fix_hint`는 `policy_query`와
  `expected_parent_revision_id`를 언급하지만 계획에는 해당하지 않는다. 새 `request_id`만 필요하다.
- `INPUT_HASH_MISMATCH`(`run_backtests`/`portfolio_backtest`): `input_digest`가 계획과 다르다.
  `plan_backtest` 응답의 값을 그대로 복사한다.
- `SHARED_PORTFOLIO` 계획을 `run_backtests`로 보내면 제출은 성공하지만 job이 `FAILED`
  (`INVALID_CONFIG: SHARED_PORTFOLIO plans execute through the portfolio runner, not per-model backtests`)로 끝난다.
- 요청이 너무 크면 계획 전에 `preflight_backtest`로 `exceeded_limits`를 확인한다.

## 스키마가 더 필요할 때

`spot-lab tool-schema plan_backtest` (13,887 bytes). action이 없는 도구라 `--action`은 쓰지 않는다.

## 안전 수칙

- 모든 체결은 `SIMULATED_ONLY`이며 실제 주문이 아니다.
- `EXPLICIT_SCENARIO` 시장규칙은 검증된 과거 규칙이 아니다. 결과 해석 전에 밝힌다.
- 기간을 여러 독립 계획으로 나누면 각 run이 현금과 정책 상태를 새로 시작한다.
