---
name: backcraft-research
description: Sky Backcraft의 정책 스윕을 생성 전 preflight하고 워크포워드·batch·공유자본·regime 비교 연구를 계획·실행한다. 단순 정책·수집·백테스트는 backcraft-experiment, 기존 결과 분석·파일 수신은 backcraft-results를 사용한다.
---

# Backcraft 리서치 스위트

견고성(robustness)과 regime 연구를 **반증 가능한 형태**로 수행한다. 모든 실행은
업비트 공개 데이터 기반의 모의 실험이며, long/cash만 지원하고 실제 주문은 없다.
요청한 단계까지만 수행한다. 계획(plan)만 요청받으면 create로 이어가지 않는다.

## 접속과 요청 확인

- 연결된 MCP에서 실제 도구 이름을 확인하고 `lab_status`로 한도를 읽는다.
  `lab_status.cli_only_tools`에 있는 도구는 아래 "CLI로 실행하는 도구"를 따른다.
  임시 터널 주소, 과거 run/dataset/policy ID를 지어내지 않는다.
- 현재 서버의 schema/action과 빌드 identity를 확인한다. 과거 CI의 VERIFIED를 현재 서버에 옮겨 붙이지 않는다. 제공되지 않는 action은 문서에 있다는 이유로 실행하지 않는다.
- research suite는 **v3 템플릿**(`schema_version: "3.0"`, `strategies: []`,
  `policy_selections: [정확한 참조들]`, `pit_policy:"STRICT_PIT"`,
  `causal_execution:"DECLARED_POLICY_WARMUP"`)만 받는다.
  금액·비중·bps는 decimal 문자열로 넣는다.
- 단일 `ExperimentSpec`의 모델/run 이벤트 규모와 한도를 계획 전에 먼저 확인하려면 `preflight_backtest`(`spot-lab call preflight_backtest`, 또는 서버 없이 같은 계산을 하는 `spot-lab preflight --request <spec>`)를 사용한다(순수 계산으로 DB·계획·작업을 읽거나 쓰지 않고 `within_limits`, `exceeded_limits`, `segment_mode_guidance`를 반환한다).

## CLI로 실행하는 도구

- 이 스킬의 `research_suite`, `portfolio_backtest`와 함께 쓰는 `policy_write`, `plan_backtest`, `preflight_backtest`는 공개 MCP 목록에 없다(`lab_status.cli_only_tools`). 서버가 있는 컴퓨터의 셸에서 `spot-lab` CLI로 실행한다. `cli_only_tools`가 비어 있는 연결에서는 MCP로 바로 부른다. `result_query`, `job_control` 등은 MCP로 부르고, 같은 이름으로 `spot-lab call`에도 쓸 수 있다.
- `spot-lab tools`: 도구마다 이름, `read`/`write`/`destructive`, 요약을 한 줄씩 출력한다.
- `spot-lab tool-schema <tool> [--action <name>]`: 입력 JSON Schema 한 줄. `research_suite`는 약 17 KB라 `--action plan`처럼 필요한 변형만 본다.
- `spot-lab call <tool> --request <file | ->`: 요청 JSON을 임시 파일에 쓰고 경로를 넘기거나, `--request -`로 stdin에 넘긴다. 성공하면 결과 JSON 한 줄을 stdout에 쓰고 종료 코드 0이다(`--pretty`는 들여쓰기). 도구 오류는 stderr에 JSON(`{"error","hint","tool"}` 또는 `{"code":-32602,"message",...}`)을 쓰고 종료 코드 1이다. `plan`의 `admission: rejected`는 오류가 아니라 종료 코드 0의 정상 응답이다.
- 데이터 루트는 `--data-root`, 없으면 비어 있지 않은 `SPOT_LAB_DATA_ROOT`, 없으면 `data`다. CLI는 그 루트의 `.cli-endpoint.json`으로 실행 중인 서버를 찾는다. 데스크톱 앱의 루트는 `~/Library/Application Support/Sky Backcraft/research`다. 서버가 없으면 `NETWORK_UNAVAILABLE: no running spot-lab server owns data root …`가 나오며, 사용자에게 알린다. HTTP 프록시 변수가 있으면 `NO_PROXY=127.0.0.1`이 필요하다.
- 도구를 처음 부르기 전에 해당 참조 문서를 읽는다: [research_suite](references/cli-research_suite.md), [portfolio_backtest](references/cli-portfolio_backtest.md), [policy_write](../backcraft-experiment/references/cli-policy_write.md), [plan_backtest](../backcraft-experiment/references/cli-plan_backtest.md), [preflight_backtest](../backcraft-experiment/references/cli-preflight_backtest.md).
- 셸이 없는 에이전트는 실행할 명령과 요청 JSON을 그대로 사용자나 운영자에게 주고 결과를 붙여 달라고 요청한다. 실행한 척하거나 다른 MCP 도구로 대신하지 않는다.

## 1. 파라미터 스윕 — 생성 전 preflight

1. 먼저 `policy_write(action="preflight")`에 request_id/family/template/mode를 넣는다. 이 호출은 정책 revision을 만들지 않는다. 계획만 요청받았으면 여기서 결과를 전달한다.
2. 아래는 S2 예제이며 사용자 파라미터로 바꾼다. SweepValue는 bare 숫자가 아니라 `{"integer":20}` 또는 `{"float":0.5}`다. 지원 parameter/type은 schema와 검증 결과를 따른다.

```json
{
  "action": "preflight",
  "request_id": "example-s2-preflight",
  "family": "S2",
  "template": {"kind": "S2", "entry_length": 20, "exit_length": 10},
  "mode": {
    "kind": "grid",
    "axes": {
      "entry_length": [{"integer": 20}, {"integer": 55}],
      "exit_length": [{"integer": 10}, {"integer": 20}]
    }
  }
}
```

tuples의 wire 형식은 `{"kind":"tuples","tuples":[{"entry_length":{"integer":20},"exit_length":{"integer":10}}]}`다.

3. joint 연구 규모까지 확인하려면 선택적 `research:{experiment,design,cost_sweep}`를 넣는다. 기존 유효 v3 experiment와 suite geometry를 사용한다. context 없는 숫자를 실제 요청의 전체 fold/market/cost 예산으로 해석하지 않는다.
4. candidate_count/exact_tuple_count/market_count/fold_count/cost_scenario_count/estimated_model_count/estimated_event_count/resource_admissible/reject_reason을 읽는다. `candidate_count_exact:false`는 unique candidate 수의 상한이며 `estimates_saturated`/notes도 전달한다. 거대한 grid는 전개 전에 거절되므로 DB에 먼저 후보를 만들어 확인하지 않는다.
5. 생성도 요청받았고 admissible이면 같은 내용으로 `action:"sweep"`을 호출한다. action이 바뀌므로 별도의 request_id를 사용한다. 현재 materialization 한도는 32 후보이며 최종 서버 admission이 기준이다.
6. 반환된 `PolicySweepResult`에서 `revisions[].reference`
   (`{policy_id, revision_id, definition_digest}`) 전체를 보관한다. 이것이
   스위트 템플릿의 `policy_selections`가 된다.
7. 완전히 적용된 immutable 정의가 같은 후보는 재사용한다. 중복 수는 `plan.duplicates_suppressed`에서 읽는다. 일부 parameter assignment만 같다는 이유로 다른 template을 같은 정책으로 간주하지 않는다.

## 2. 리서치 스위트 — 반드시 plan 먼저

1. `research_suite`에 `action: "plan"`으로 요청을 넣고 보고서를 읽는다.
   `candidates/markets/folds/cost_scenarios/planned_runs/comparison_cells/
   estimated_run_events/estimated_storage/admission/suggestions`가 나온다.
   실행 한도: runs 64, comparison cells 256, folds 12, scenarios 4,
   aggregate run events 400,000.
2. `admission: rejected`면 숫자로 초과 이유를 사용자에게 보여주고
   `suggestions`를 따라 분할을 제안한다. **마켓 분할은 선택 의미가
   보존**되지만, candidate 분할·시나리오 축소는 selection 집계가 바뀌므로
   warning을 그대로 전달하고 이미 승인된 조정 범위가 없으면 선택을 묻는다. 자동으로 연구 의미를
   바꾸지 않는다.
3. 실행도 요청받았고 admission이 허용되면 같은 요청으로 `action: "create"`를 실행한다. 템플릿에 dynamic
   cost model(`costs.dynamic`)이 있으면 cost sweep과 조합할 수 없다(create가
   거절한다) — 고정 모델로 스윕하거나 스윕을 생략한다.
4. 진행 조회: `get`(요약: status/completed_runs/selected_folds 및 `winner_consistency_ratio` — 완료된 평가 폴드 중 최다 선정 후보의 일관성 비율), `cases`,
   `comparisons`(fold·scenario·후보별 net_pnl/MDD/turnover), `pause`,
   `resume`. walk-forward는 fold마다 selection으로 winner를 확정한 뒤
   evaluation을 실행한다. winner가 확정된 fold의 evaluation은 winner 변경 없이
   재해석한다.

## 3. 공유자본 포트폴리오 (하나의 현금 풀)

1. experiment에 `capital_mode:"SHARED_PORTFOLIO"`를 명시하고 `plan_backtest`로 평가 범위를 포함한 plan을 freeze한다. 기존 독립 모드 plan을 이 경로에 그대로 제출하지 않는다. 포트폴리오는
   **마켓당 정확히 하나의 admitted 전략**을 요구하므로 plan의 markets와
   포트폴리오 assets를 일치시킨다.
2. `portfolio_backtest`에 `{action:"create",request:{...}}`로 넣는다:
   - `request_id`, `plan_id`, `input_digest`(plan 반환값 그대로)
   - `portfolio`: `initial_cash`, `assets[].market/max_weight`, 
     `risk{max_gross_exposure, min_cash_weight, drawdown_stop}`,
     `arbitration`(기본 PRIORITY, PRO_RATA/SCORE_RANKED 선택)
   - 선택 `split_at_utc`: 공유 `decision_interval` 격자의 **interior close**(`range.start() < split_at_utc < range.end() - decision_interval`, `decision_interval`·`execution_resolution` 모두 정렬)여야 한다. 첫 구간이 경계 판단을 평가하고 두 번째 구간이 미체결 의도를 정산하며 공유 현금·전략·regime 상태를 이어 실행한다. 요약에 `split_at_utc`가 기록되며 내부 분할이 단일 run 이벤트 한도를 높이지는 않는다(독립 `BACKTEST`의 `execution_resolution` interior open과 구분).
   - 제약: gross + reserve ≤ 1, `latency_ms` 0, 수동(passive) 체결 정책(`PASSIVE_BUY`/`PASSIVE_LIMIT`) 미지원. 단, `ExperimentSpec.protection`(`PositionProtectionPolicy`: `hard_stop_loss_bps`, `take_profit_bps`, `trailing_stop_bps`, `intrabar_path`)은 독립 백테스트와 동일한 OCO 보호 규칙으로 지원된다.
3. 선택으로 `regime` 게이트를 넣는다: `classifier`(revision 문자열,
   sma_long/sma_mid/sma_short, slope/vol/atr lookback, 선택적
   high/low_vol_annualized)와 `rules`(trend_up/trend_down/chop/unknown 각각
   `{kind:"ENABLED"}` | `{kind:"DISABLED"}` | `{kind:"REDUCED_EXPOSURE",max_weight:"..."}`). warmup 미완 구간은 UNKNOWN 규칙이
   적용된다. 게이트는 전략 on/off와 exposure cap만 하고 임의 주문을 만들지
   않는다. 안전 cash를 원하면 unknown에 DISABLED를 지정하며 사용자가 동결한 gate를 임의로 바꾸지 않는다. classifier parameters 전체가 identity에 포함되므로 revision 문자열만 같다고 같은 분류라고 보지 않는다.
4. 제출된 job은 `job_control(get)`의 해당 attempt terminal output을 확인해 portfolio run_id를 얻는다. 응답 손실은 같은 request_id/job의 durable readback으로 확인한다. 관찰 만료만으로 재제출하거나 취소하지 않는다.
5. 기존 조회: `get`(요약: status, totals — terminal_equity/total_return/
   max_drawdown/turnover/total_fees/price_cost_drag/exposure_seconds/
   rejected_signals/rejection_reasons — 과 benchmarks: CASH, 자산별
   B&H, static allocation), `facts`(kind: intent/fill/rejection/mark,
   offset/limit 페이지), `list`.
6. 공개 `result_query`의 `portfolio_summary`, `portfolio_equity`, `portfolio_allocations`, `portfolio_rebalances`, `portfolio_contributions`, `regime_timeline`, `regime_summary`로 연구용 projection을 읽는다. 페이지의 next_offset을 따른다. AVAILABLE의 data와 UNAVAILABLE의 reason을 구분하고, 기존 projection 누락이나 regime 미설정을 0 손익으로 해석하지 않는다. 세부 회계와 파일 수신은 [backcraft-results](../backcraft-results/SKILL.md)를 따른다.

## 4. 해석 수칙

- **total return 하나로 성공 판단 금지.** MDD 감소, turnover, rejected
  signal 이유 분포, benchmark 대비 excess를 함께 본다. 후보 스윕이나 반복 탐색 후에는 `result_query({action:"diagnostic_digest", run_id, model_id?, trial_count})`에 누적 시도 후보 수(`trial_count`)를 넣어 다중 가설 검정 보정 지표인 **Probabilistic Sharpe Ratio (`psr`)**·**Deflated Sharpe Ratio (`dsr`)** 및 `overfit_risk`를 함께 점검한다.
- 거절된 신호는 실패가 아니라 자본 제약의 기록이다. `rejection` facts의
  이유(INSUFFICIENT_CASH, GROSS_EXPOSURE_CAP 등)로 자본 배분 병목을 읽는다.
- regime 게이팅 비교는 always-on vs 게이팅을 같은 기간·비용으로 나란히
  실행해 return/MDD/turnover를 나란히 제시한다. 예를 들어 S2 always-on과 TREND_UP-only를 같은 frozen plan/portfolio 가정으로 비교하고 UNKNOWN 구간과 label별 trade/fee/transition도 보여준다. regime 조건을 engine에 임의로 하드코딩하거나 분류기를 교체하지 않는다.
- 시장규칙이 EXPLICIT_SCENARIO면 결과 해석 전에 미검증 가정임을 밝힌다.
  모든 결과는 SIMULATED_ONLY 모의 실행이다.

## 5. 안전 수칙

- 실제 주문·계좌 접근·private API 요구는 하지 않는다.
- MCP를 통한 외부 Evidence 등록 기능은 퇴역해 제공되지 않으므로 호출을 시도하지 않는다.
- 연구 전략을 실시간 시장으로 검증할 때는 `paper_session_write`(Upbit WebSocket 실시간 + 단절·재시작 시 REST 자동 보충)를 사용한다. **`automation_session_write`에서는 절대로 `MOCK` 모드를 시작하지 않는다** (`automation_session_write`는 실계좌 `LIVE` 전용이며 `MOCK` 생성은 퇴역했다).
- 같은 데이터 루트의 실행 중 서버가 있으면 그 서버에 요청을 보내는 `spot-lab call`/`tools`/`tool-schema`만 쓴다.
  루트를 직접 여는 `spot-lab research-suite`, `policy-write`, `storage-maintenance` 등은 실행하지 않고 SQLite를
  직접 수정하지 않는다.
- 사용자가 이미 지정한 기간·시장·파라미터는 재확인하지 않는다. 누락된 필수
  입력(범위·마켓·정책 참조·자본·제약)만 묻는다.
- 요청 범위 밖의 기능(L2 orderbook, short, 실제 주문, ML 분류기)을 임의로
  추가하지 않는다.

## 필요한 자료만 읽기

- 후보 요청과 preflight: [policy-write](../../docs/schema/policy-write.json), [preflight report](../../docs/schema/sweep-preflight-report.json).
- suite 계획·실행: [action](../../docs/schema/research-suite-action.json), [request](../../docs/schema/research-suite-request.json).
- 공유 결과: [result-query](../../docs/schema/mcp-result-query.json), [summary](../../docs/schema/portfolio-result-summary.json), [regime summary](../../docs/schema/portfolio-regime-summary.json).
- MTF 데이터와 warmup은 [backcraft-experiment](../backcraft-experiment/SKILL.md)를 따른다. 저장소 밖에서는 실제 MCP 계약을 읽고 없는 상대 문서를 가정하지 않는다.
