---
name: backcraft-results
description: Sky Backcraft의 기존 독립 모델·공유 포트폴리오·regime 결과와 비용·기여도를 조회하고 export 파일을 수신·검산한다. 결과 비교·파일 다운로드·검증 요청에 사용한다. 새 연구 실행이나 정책·데이터 변경은 시작하지 않는다.
---

# Backcraft 결과 분석·파일 수신

기존 실행을 정확히 설명하고, 요청받은 파일은 **클라이언트에 실제 수신한 뒤** 전달한다.
결과 분석만 요청받았다면 새 백테스트나 정책 수정을 시작하지 않는다.

## CLI로 실행하는 도구

- 이 스킬의 `paper_review_query`와 함께 쓰는 `portfolio_backtest`(`get`/`facts`/`list`)는 공개 MCP 목록에 없다(`lab_status.cli_only_tools`). 서버가 있는 컴퓨터의 셸에서 `spot-lab` CLI로 실행한다. `cli_only_tools`가 비어 있는 연결에서는 MCP로 바로 부른다. `result_query`, `history_query`, `paper_session_query`, `artifact_query` 등은 MCP로 부르고, 같은 이름으로 `spot-lab call`에도 쓸 수 있다.
- `spot-lab tools`: 도구마다 이름, `read`/`write`/`destructive`, 요약을 한 줄씩 출력한다.
- `spot-lab tool-schema <tool> [--action <name>]`: 입력 JSON Schema 한 줄. 예: `spot-lab tool-schema paper_review_query --action decision`.
- `spot-lab call <tool> --request <file | ->`: 요청 JSON을 임시 파일에 쓰고 경로를 넘기거나, `--request -`로 stdin에 넘긴다. 성공하면 결과 JSON 한 줄을 stdout에 쓰고 종료 코드 0이다(`--pretty`는 들여쓰기). 도구 오류는 stderr에 JSON(`{"error","hint","tool"}` 또는 `{"code":-32602,"message",...}`)을 쓰고 종료 코드 1이다.
- 데이터 루트는 `--data-root`, 없으면 비어 있지 않은 `SPOT_LAB_DATA_ROOT`, 없으면 `data`다. CLI는 그 루트의 `.cli-endpoint.json`으로 실행 중인 서버를 찾는다. 데스크톱 앱의 루트는 `~/Library/Application Support/Sky Backcraft/research`다. 서버가 없으면 `NETWORK_UNAVAILABLE: no running spot-lab server owns data root …`가 나오며, 사용자에게 알린다. HTTP 프록시 변수가 있으면 `NO_PROXY=127.0.0.1`이 필요하다.
- 도구를 처음 부르기 전에 [paper_review_query](references/cli-paper_review_query.md) 또는 [portfolio_backtest](../backcraft-research/references/cli-portfolio_backtest.md)를 읽는다.
- 셸이 없는 에이전트는 실행할 명령과 요청 JSON을 그대로 사용자나 운영자에게 주고 결과를 붙여 달라고 요청한다. 실행한 척하거나 다른 MCP 도구로 대신하지 않는다.
- 같은 데이터 루트를 서버가 소유하면 서버를 거치는 `spot-lab call`/`tools`/`tool-schema`만 쓴다. 루트를 직접 여는 명령(`daily-debrief-receipt` 등)은 실행하지 않는다. `verify-export`, `metrics-review` 같은 `--directory` 명령은 수신한 로컬 파일만 읽는다.

## 실행 찾기와 비교

- 현재 MCP 도구/스키마(CLI 전용 도구는 `spot-lab tool-schema`)를 확인한다. 주어진 `run_id`가 있으면 바로 조회한다. 없으면 `history_query(action="runs")`에서 찾고 후보가 여럿이면 날짜·시장·정책으로 좁힌다. 표시 이름이나 과거 예제 ID로 추정하지 않는다.
- 먼저 실행의 capital_mode와 종류를 확인한다. 독립 모델 실행은 `result_query({action:"summary", run_id})`, 공유 portfolio run은 `portfolio_summary`와 `portfolio_backtest(get)`을 사용한다. 실시간 모의투자(Upbit WebSocket + 단절 시 REST 자동 보충)를 조회하는 `paper_session_query`(`list`/`get`)는 `capital_mode: "INDEPENDENT_MODELS"`로 마켓별 독립 자본·수수료를 식별한다. 공유 실행이 일반 runs 이력에서 안 보이면 `portfolio_backtest(list)`로 찾는다. 조회 종류를 바꾸기 위해 새 run을 만들지 않는다.
- 독립 summary의 `market`, `strategy`, `policy_ref`, `status`, `initial_cash`, `terminal_equity`, `total_return_ratio`, `total_fees`, `fill_count`, `closed_positions`, `open_positions`, `win_rate`, `payoff_ratio_r`, `breakeven_win_rate`, `max_consecutive_losses`, 사유를 사용한다. review의 `equity_metrics`에서는 수익률·MDD·Sharpe·Sortino와 함께 과적합/낙폭 깊이 지표인 `calmar`(연환산 수익률 ÷ 최대낙폭)와 `ulcer_index`(구간 전체 고점 대비 낙폭의 RMS)를 확인할 수 있다. family가 같아도 다른 revision/model은 별개다. 독립 모델의 기말자산을 합쳐 공유 포트폴리오 수익률로 보고하지 않는다. 공유 실행은 실제 한 cash pool의 결과를 읽는다.
- `total_return_ratio`는 비율이다. 퍼센트 표시는 ×100하고 원본 JSON 값과 단위를 보존한다. `null`과 `financial_null_reason`은 0/무손실로 바꾸지 않는다. 반대로 실제 완료됐지만 매매가 없었던 모델의 0 수익률은 차단 모델과 구분한다.
- 승률(Win rate) 해석 시 단독 수치로 우열을 단정하지 않고 손익비 `R`(평균 이익 ÷ 평균 손실 또는 목표/손절 비율)에 따른 **손익분기 승률 `1 / (1 + R)`**(예: `2R`이면 `33.3%`, `1.5R`이면 `40.0%`, `1R`이면 `50.0%`) 및 표본 수(`closed_positions`)와 함께 대조한다. 관측 승률이 손익분기 승률의 `±5%p` 이내면 `"손익분기 근처(동전 던지기에 가까움)"`로 명시한다. 어떤 종목·정책·신호도 `"매수 추천"`이나 `"승리 전략"`으로 포장하지 않고 항상 `"동결된 규칙/조건과 일치함"`으로 서술한다.
- 상세 확인이 필요할 때만 `result_query(action="costs", run_id, model_id)` 또는 `action="ledger"`를 사용한다. 전략 병목과 과적합 위험을 한 번에 정량 진단할 때는 원장 전체를 여러 페이지 넘기기 전에 `result_query({action:"diagnostic_digest", run_id, model_id?, trial_count?})`를 우선 호출해 `cost_leakage`(명시 수수료·내재 가격비용 드래그·무비용 가상 수익률), `execution_funnel`(`VolumeCap`·`PassiveNotPenetrated`·자본/규칙 차단 병목), `exit_efficiency`(MFE 포착률, 장중 수익 후 손실 마감한 `profit_giveback_episodes` 비율), `overfitting_guard`(`psr`·`dsr`·`overfit_risk`), `findings`를 읽는다(`INSUFFICIENT_SAMPLES` 등 null 사유를 0으로 바꾸지 않는다). ledger 인자는 `query` 안에 넣는다:

```text
{action:"ledger", query:{run_id, model_id, section:"episodes", range:null, cursor:null, limit:100}}
```

`signals`, `orders`, `order_events`, `fills`, `episodes`, `equity` 중 필요한 section만
읽고 반환된 cursor를 그대로 이어간다. 한 페이지나 잘린 출력으로 전체 건수를 추정하지 않는다.
화면용 요약 곡선이 필요할 때는 `result_query({action:"equity_chart", run_id, model_id, max_points:256})`
(`max_points` 2–1000, 직렬화 상한 352 KiB 초과 시 극값 보존 자동 다운샘플링)을 사용한다.
전체 원장이 필요하면 페이지 조회로 재구성하지 말고 export 파일을 수신한다.

## 공유 포트폴리오·Regime 결과

- 요약: `result_query({action:"portfolio_summary",run_id})`의 initial_cash/terminal_equity/total_return/max_drawdown/cash_weight/turnover/fees/embedded_cost/portfolio_pnl을 읽는다. ratio 표시는 원본 단위를 보존한다.
- equity/allocations/rebalances와 regime_timeline은 `{action:"portfolio_equity",run_id,offset:0,limit:100}` 형식으로 필요한 action만 조회한다. `data.next_offset`을 그대로 이어가며 total_count와 반환 행 수를 구분한다. 현재 projection 페이지 상한은 500이며 일반 model-ledger 한도와 다르다.
- 모든 portfolio/regime projection은 `{status:"AVAILABLE",data:...}` 또는 `{status:"UNAVAILABLE",reason:...}`다. LEGACY_PROJECTION_MISSING이나 REGIME_NOT_CONFIGURED를 0 수익률·빈 성공으로 바꾸지 않는다. 기존 facts는 `portfolio_backtest(action="facts",run_id,kind,offset,limit)`로 확인할 수 있다.
- `portfolio_contributions`의 market와 policy는 같은 경제 손익의 두 분해 축이다. **market net_pnl 합 + residual = portfolio_pnl**을 Decimal로 응답의 tolerance(현재 0.00000001) 안에서 검산한다. 두 축을 합산하지 않으며 이미 net에 포함된 fees/embedded_cost를 다시 차감하지 않는다.
- cash_drag=0은 명목 no-yield cash 회계다. 미관측 기회비용이 없다는 투자 결론이나 benchmark 대비 cash 손실로 해석하지 않는다. MDD는 관측된 equity marks 기준이다.
- `regime_summary`에서 label별 time/PnL/MDD/trades/turnover/cost/transitions, `regime_timeline`에서 시장별 previous/current/time/reason/feature reference를 읽는다. UNKNOWN은 warmup/분류 미완의 명시적 상태다. 사용자 gate가 DISABLED인지 확인하고 cash 동작을 설명한다. 서로 다른 classifier parameter/dataset/interval 결과를 같은 label 이름만으로 동등하게 비교하지 않는다.
- shared 결과를 구버전 model export와 혼동하지 않는다. 요청한 run 종류의 export가 실제 제공되는지 확인하고, 없다면 지원되는 공개 projection을 전달하며 전체 ledger 파일을 받은 것으로 보고하지 않는다.

## 비용·청산 해석

- 원장 fill의 기존 `price_cost_attribution`은 **KRW/기준자산 1단위** 차이값이다. 최신 MCP fill의 `price_difference_per_unit`, `price_cost_attribution_unit`, `embedded_price_cost_quote`를 함께 읽는다.
- 실제 금액 기준 비용은 단위가격 차이 × 체결수량이다. 예: `43000 KRW/BTC × 0.07028686 BTC = 3022.33498 KRW`. float 대신 Decimal로 검산한다. 유리한 체결의 음수도 임의로 0으로 보정하지 않는다.
- 최신 costs 응답의 `price_cost_attribution_unit=KRW`와 review의 cost schema/unit을 확인한다. 이 가격 비용은 이미 체결가격에 반영되어 있으므로 현금·손익에서 다시 차감하지 않는다. 구버전 review의 단위가격 합계를 최신 KRW 집계로 오해하지 않는다.
- episode의 기존 `exit_reason`은 실행 결과를 담는 레거시 필드명이다. 최신 응답의 `exit_details.strategy_exit_reasons`와 `exit_details.execution_result`를 분리해 제시한다. 원본 신호 이유를 임의의 자연어 전략 조건으로 바꾸지 않는다.
- 미청산 episode는 종료 사유가 없다. 강제 기말청산 `ARTIFICIAL_TERMINAL_EXIT`은 전략이 발동한 청산으로 세지 않는다.

## 전체 파일 받기

1. 이미 원하는 export가 있으면 해당 export job이나 `artifact_query({action:"list",run_id})`로 메타데이터를 찾는다. 같은 파일명이라도 export 버전·범위·artifact ID가 다를 수 있으므로 섞지 않는다. export job ID가 없으면 `history_query(action="jobs")`의 EXPORT 후보를 `job_control(get)`으로 열어 요청한 run·market 범위와 `artifacts[].run_id`가 일치하는지 확인한다. job 목록의 이름이나 시각만으로 수신 대상을 고르지 않는다.
2. 새 export가 요청 범위에 필요하면 `export_report`에 request_id/run_id와 요청 범위(전체는 `market:null`, 특정 종목은 해당 market)를 넣어 제출하고 `job_control(get)`으로 terminal 상태를 확인한다. 제출 직후 artifact ID만 받았다고 다운로드 완료라 하지 않는다.
3. 완료 응답의 최상위 `artifacts`에서 파일명·형식·크기·SHA-256과 `retrieval.tool_name/read_arguments`를 얻는다. 서버 로컬 경로는 다운로드 링크가 아니다.
4. 저장소와 실행 가능한 클라이언트가 있으면 기존 수신기를 재사용한다. 아래 명령은 **저장소 루트에서** 실행하며, URL은 현재 연결의 실제 URL, 출력은 새 클라이언트 디렉터리로 바꾼다:

```sh
python3 scripts/python/download-export.py \
  --mcp-url "$BACKCRAFT_MCP_URL" \
  --job-id "$BACKCRAFT_EXPORT_JOB_ID" \
  --output "$BACKCRAFT_RECEIVE_DIR"
```

주소를 과거 Quick Tunnel 값으로 고정하지 않는다. 수신기는 표준 라이브러리만 쓰고
기존 파일을 덮어쓰지 않는다. 완료 export job의 파일 집합을 함께 받아 manifest와
review/ledger의 대응 관계를 유지한다. v4에서는 job으로 manifest만 먼저 수신하고
manifest의 정확한 ID·해시로 나머지 파일을 읽는다. 구버전 수신의
`manifest_references_followed=false` 경고를 성공적인 manifest 참조 검증으로 보고하지
않는다. 교정된 참조가 필요하면 원본을 보존한 새 export를 사용한다.

수신기가 없는 환경에서는 `retrieval.read_arguments`로 `artifact_query`를 호출한다.
`HEX`를 바이트로 디코딩하고 offset·chunk 크기·chunk SHA를 검증하며 `next_offset`을
끝까지 따른다. 마지막에는 전체 bytes/SHA와 제공된 gzip 해제 후 bytes/SHA도 확인한다.
큰 HEX를 답변에 붙이지 않는다. 파일로 쓸 실행 환경이 없으면 수신을 완료했다고 하지 말고
확인한 메타데이터와 호출 인자, 파일 저장에 필요한 환경을 명확히 전달한다.

## 자동매매·실거래 복기

### Paper의 수동 JSON 복기

- 현재 도구 스키마에 `review_events`가 있을 때
  `paper_session_query({action:"review_events",session_id,after_sequence:null,as_of_sequence:null,limit:50})`로
  시작한다. 반환 `as_of_sequence`를 고정하고 `page.next_cursor.sequence`를
  `after_sequence`로 보내 다음 페이지를 읽는다. 제한은 1–100행과 원본 이벤트
  JSON 128 KiB다. RESOURCE_LIMIT이면 limit을 줄이고, 단일 행도 초과하면 미수신으로 남긴다.
- `page.total_count`는 cutoff까지 전체 prefix, `returned_count`는 이번 페이지다.
  중간 cursor부터 시작한 마지막 페이지를 전체 이력으로 보고하지 않는다.
  종목·모델·판단을 시간축만으로 합치지 않고 원본 outcome/reasons/상태/목표를 유지한다.
- `configuration`은 원래 실행 설정이다. policy_ref의 정확한 ID/revision/digest로
  `policy_query(get)`을 연결하고 현재 head나 코인/전략 이름으로 정책을 추정하지 않는다.
  원본 AST의 AND/OR/NOT·규칙 순서와 Decimal/f64·단위를 그대로 보존한다.
- 현재 lifecycle·freshness·제한된 회계 검증은
  `paper_session_query({action:"request",request_id:configuration.request_id})`로 읽는다.
  found/session_id/policy_ref를 확인하고 `session.sequence`가 cutoff와 같을 때만
  그 현재 검증 결과를 해당 prefix에 연결한다. 다르면 검증 범위를 분리한다.
- 기존 `list/get/events`는 polling/reconciliation으로 원장을 진행시킬 수 있다.
  순수 복기 요청에 대한 fallback으로 호출하지 않는다. 저장된 판단 복기는 읽기 전용
  `paper_review_query`(`decision`/`audit_rules`/`audit_indicators`/`compare_contract`/`shadow`/`counterfactual`)로
  원장 부작용 없이 한다. 세션 목록·상세·이벤트·요청 영수증은 이 도구가 아니라 `paper_session_query`다.
  `paper_review_query`가 MCP 목록에 없으면 `spot-lab call paper_review_query`로 부른다.
  `review_events`와 `paper_review_query`를 모두 쓸 수 없으면
  기존 Request·정책 조회의 확인 범위와 새 서버/스키마 배포 필요성을 보고한다.
- `paper_review_query({action:"shadow", request:{session_id, market, expected_session_sequence, expected_baseline_policy_ref, candidate_policy_ref, cutoff}})`는 검증(`PASS`)된 실행 중 PAPER 세션의 0이 아닌 sequence와 확정 `cutoff`를 고정하고, 격리된 인메모리 가상 계좌에서 `candidate_policy_ref`를 같은 `cutoff`까지 재실행해 `baseline`/`candidate` 요약·차이 집계(`decision_disagreements`/`risk_disagreements`/`execution_disagreements`/수수료·가격비용·자산 차이)·최대 100건의 `decision_differences`를 반환한다. `real_orders_emitted: 0`, `promotion_applied: false`이며 정책 승격이나 주문 전송을 하지 않는다. 오프라인 동일 run 내 독립 모의 모델 비교는 CLI `spot-lab shadow-compare --directory <수신 디렉터리> --baseline <model-id> --shadow <model-id>`를 사용한다(동일 마켓·동일 decision cutoff/source bar 필수, `SHARED_PORTFOLIO` 불가, `real_orders_emitted: 0`).
- 저장된 조건별 평가 trace가 없으면 UNKNOWN/NOT_CAPTURED이며 FALSE 또는
  NOT_EVALUATED라고 추정하지 않는다. 사후 값 비교는 저장 snapshot에서의 재구성으로
  표시한다. 회계/event/reference PASS를 전략·지표·공급자 최초 관측·수익성 검증으로
  확대하지 않는다. 후보 중복 규칙/비교 결과가 없으면 기회 수와 가상 손익은 미제공이다.

관련 계약과 구분된 예제는 [읽기 전용 JSON 복기](../../docs/json-review.md)와 [확장 JSON 복기 계약](../../docs/json-review-extensions-2026-10-20.md)을 사용한다.

연구 run과 실시간 모의투자(`paper_session_write`)·실투자 자동매매(`automation_session_write`, `LIVE` 전용) `session_id`를 구분한다.
MCP를 통한 외부 Evidence 등록 기능은 퇴역해 제공되지 않으며, **`automation_session_write`에서는 절대로 `MOCK` 모드를 시작하지 않는다**(실시간 모의투자는 반드시 `paper_session_write`를 사용하고, `automation_session_write`는 실계좌 `LIVE` 전용이다).
private `trading:read`가 있는 경우 `automation_session_query`의 `decisions`/`decision`/`performance`/`dashboard`로 저장된 당시 캔들·지표·이유와 원장을 읽는다. `LIVE`(및 SQLite에 남아 있는 과거 종료 `MOCK` 이력 조회 시 해당 모드)·동결 정책 버전·원가/평가 근거와 null 사유를 보존하며 과거 `MOCK` 이력을 실거래 성과로 혼동하지 않는다. 현재 시세로 과거 판단을 재실행하거나 현금 흐름을 수익으로 표시하지 않는다.

- `automation_session_query({action:"dashboard", session_id, kst_date?})`는 다음을 분리해 반환한다:
  - `market_regime`: 선택 마켓·주기의 **최신 33개 연속 확정 decision bar**로 운영 regime(`Ready`/`Stale`/`InsufficientHistory`/`DataGap`/`Unavailable`)을 판정한다.
  - `entry_readiness`: 6개 독립 축(`execution_state`, `data_ready`, `trading_control_active`, `transmission_permitted`, `order_capable`, `active_holding_risk_krw`)과 `can_enter_new_position`·`entry_block_reasons`를 분리한다(`RUNNING`/`READY` 상태 뒤에 진입 차단이 숨지 않는다). 정책이 `used < limit` 조건식에 `ENTRY_QUOTA` 라벨을 선언했으면 정수 한도(`cumulative_entries_used`/`cumulative_entry_limit`)와 `POLICY_ENTRY_LIMIT_EXHAUSTED`를 `MARKET_CONDITION_UNMET` 및 risk/admission/reconciliation 차단과 구분한다.
  - `session.protection`(`PositionProtectionState`) 및 `automation_session_write`: `LIVE` 전용 `start`의 선택적 `risk.hard_stop_loss_bps`(1~10,000 bps)로 하드 스톱을 지정할 수 있으며, `PositionProtectionState`는 `average_fill_price`·`strategy_reference_price`·`stop_loss_trigger_price`(`strategy_reference_price * (1 - hard_stop_loss_bps / 10,000)`)·`estimated_liquidation_price`를 분리하고 **`actual_qty > 0`, `hard_stop_loss_bps > 0`, `strategy_reference_price > 0`을 모두 충족할 때만** `protection_active: true`가 된다. `stop` 응답의 `stop_report`는 전략 보유(`StrategyAcquired`)와 자동매매가 건드리지 않는 사용자 기존 보유(`UserHeld`)를 구분한다.
  - `daily_debrief`(선택적 `kst_date` `YYYY-MM-DD`로 과거 일자 복기 가능, 마감 이후 늦게 수신된 체결 `late_received_fill_count` 포함): 세션 귀속 손익(`intraday_realized_pnl_krw`/`intraday_net_pnl_krw`/`cumulative_session_net_pnl_krw`)과 전체 계좌 자산 변동(`opening_equity_krw`/`observed_equity_krw`/`account_equity_change_krw`/`balance_reconciliation_delta_krw`)을 분리하며, 기초 자산(`opening_equity_krw`)은 **정확한 KST 일자 경계(`00:00:00 KST` = 전일 `15:00:00Z`) 관측만** 허용한다.
  - `alexandria_receipt` / `latest_alexandria_receipt`: 로컬 디브리프의 `mode`·`account_identity`·`kst_date`·`logical_key`(`backcraft/daily-debrief/{account_identity}/{kst_date}`)·`source_digest`에 바인딩하며, 원격 바이트 해시 `note_content_hash` 및 source/index/verification 독립 플래그(`null`은 미제공이지 `false` 아님)를 구분해 표시한다.
- 오프라인 KST 일일 복기/영수증 CLI: `spot-lab daily-debrief --request <json-or-toml>`은 입력 KST 경계 잔고·체결시각을 정산하고 고정 `idempotency_key`를 산출하며(외부 쓰기 없음), `spot-lab daily-debrief-receipt --request <json-or-toml> [--data-root data]`는 계정·KST 일자·`source_digest`에 바인딩된 Alexandria readback 영수증을 로컬에 적재한다(이 명령은 루트를 직접 연다. 실행 중인 서버가 소유한 데이터 루트에는 쓰지 않는다).

export_manifest/export_read로 6개 CSV/JSON/Markdown 파일을
받아 snapshot·파일·청크 해시와 전체 길이를 검증한다. 연구 artifact_query에는
이 private 파일이 없다. [거래·복기 계약](../../docs/live-trading-mcp.md)을 따른다.

복기/다운로드 요청은 live_order_control enable 또는 거래 시작 승인이 아니다.
전송이 OFF여도 기록을 조회할 수 있다. 단순 결과 조회를 위해 ON으로 바꾸지 않는다.

## 검산, 이력, 보고

- 독립 검산 요청은 `verify_run({request_id,artifact_id,replay:false})`로 제출하고 완료된 report의 status/findings를 확인한다. 재생 요청에만 `replay:true`를 사용한다. artifact ID는 해당 패키지에서 실제 반환된 것을 쓴다.
- 로컬 파일은 `spot-lab verify-export --directory <수신 디렉터리>`로 검산한다. `replay-export`는 기록된 source/lock/toolchain/engine 조건을 충족해야 한다. 불일치를 숨기거나 버전 검사를 끄지 않는다. 원래 소스의 재생과 현재 소스의 독립 검산을 구분한다.
- 검증된 로컬 export에서 추가 투영이 필요할 때는 읽기 전용 CLI를 사용한다:
  - `spot-lab metrics-review --directory <수신 디렉터리>`: 독립 모델(`SHARED_PORTFOLIO` 제외)의 `ResultInterpretationContext`, 위험 중심 지표(`RiskCentricPerformanceSummary`: payoff ratio·trade 기대값·낙폭 회복 기간·반복 재진입 손실·최고 수익 편중·MFE/MAE 괴리·`cash_hold_loss_avoidance_counted_as_profit: false`), 관측 기준 KST 일별 구간(`kst_daily_slices` — 자정 경계 잔고가 아닌 관측 mark 양 끝점)을 산출한다.
  - `spot-lab reproduction-package --directory <수신 디렉터리>`: 검증된 경제 사실과 `original_artifact_sha256`·`replay_inputs`·데이터셋/정책/판단 해시만 담은 redacted JSON(`spot-lab-reproduction-evidence-v2`)을 출력한다. 정확한 재생을 위해서는 원본 `replay-export` 패키지를 그대로 보관해야 한다.
- 기존 파일·원장·run 해시는 보존한다. 구버전 숫자를 원본 파일에 덮어써 고치지 않는다. 비교 보고에는 단위·schema와 수정 전후 의미를 함께 적는다.
- `cause=UNKNOWN`에 `OFFICIAL_COMPLETED_MAINTENANCE_MATCH`가 붙어도 실제 중단 시작이 확인된 것은 아니다. 근거와 불확실성을 함께 표시하고, 봉을 보간하거나 차단을 풀지 않는다.
- `lab_status`의 구현 라벨, source-bound verification_receipt, CI 성공, 파일 해시 일치, 독립 검산, 재생 성공은 서로 다른 증거다. VERIFIED는 현재 응답의 code_revision/source/lock/schema/engine/toolchain에 묶인 빌드 검증이며 수익성이나 소비자 E2E 증거가 아니다. receipt 없는 IMPLEMENTED_UNVERIFIED와 기능 부재도 구분한다. 실제 확인한 단계만 성공으로 보고한다.

최종 답변에는 비교 요약, run/정책 revision 식별자, null/차단 사유, 수행한 검증,
실제로 저장된 파일 링크와 해시를 필요한 만큼 제공한다. 파일이 없으면 가짜 링크를 만들지 않는다.

## 엔진이 기록한 매수·미매수 이유

기간별 현황과 개별 판단 비교는 현재 도구 목록에 `decision_analysis_query`가
제공될 때 사용한다. `overview`의 `population`에 원본 세션을
`source:{family:"paper"|"automation",session_id}`로 명시하고 UTC 반개구간
`period:{start,end}` 및 필요한 저장 정책·종목을 지정한다. 반환된
`source_snapshot.selection`을 그대로 유지해 `decisions`의 목록과 `decision`의
원본 근거를 읽는다(`decision`은 선택적 `detail`로 전체 `condition_trace` 행을 포함하는 `"trace"`(기본값)와 원시 조건 행을 생략하고 `unified_rationale`·`condition_trace_capture`·action/사유만 유지하는 `"summary"`를 지원한다). 목록은 `page:{offset,limit}`과 선택적인 단계·원본 사유·
전략/제약 후 action·execution 상태 필터를 사용한다. `compare`의
`against:{kind:"previous"}`는 같은 세션·종목·근거 경계의 직전 실제 판단을
비교하며, 필터에 남은 직전 행을 뜻하지 않는다. 선택 기간 이전 기록이면
`compared_source_snapshot`의 별도 비교 구간을 보존하고 기간 총계에 합치지 않는다. 명시 비교는
`against:{kind:"selected",selection,decision_id}`로 각 선택의 근거 경계를 유지한다.

`totals.decisions`는 판단 시각이 선택 기간에 속하는 기록 수다.
`unplaced_decisions`와 목록의 `unplaced_count`는 기간 포함 여부를 확인할 수
없는 별도 기록이며 기간 총계로 합치지 않는다. 조건 occurrence와 사유별
distinct_decisions, 주문·체결 수의 단위를 구분하고 비율이나 수익 기여도를
추정하지 않는다. Paper는 event prefix를, automation은 변경되지 않은 현재
저장 스냅샷 digest를 사용한다. Automation stale 응답은 과거 복원 불가를
뜻하므로 조용히 최신 근거로 바꾸지 말고 명시적 새로고침으로 새 조회를 만든다.
조회 한도 초과를 잘린 기간 통계로 바꾸지 않는다. Automation 조회는 기존
trading-read 권한이 필요하며 이 분석을 위해 게이트를 켜거나 전략을 재개하지 않는다.
도구가 아직 없으면 기존 단건 조회의 제공 범위와 배포 필요성을 구분해 알린다.

실제 도구 스키마와 저장 응답을 먼저 확인한다. Paper는 `paper_review_query`의
`decision`에 `selection:{session_id,event_sequence,as_of_sequence,signal_id}`를
넣고 선택한 원본 signal ID와 inclusive cutoff를 고정한다. `signal_id`는 해당
이벤트에서 실제 반환된 값만 사용하며, 신호가 여러 개면 명시적으로 선택한다.
Automation은 `automation_session_query(action="decision",session_id,intent_id)`를 사용한다.

`recorded_decision`의 실제 비중·원시/제약 후 목표 비중·조건별 operand/operator와
평가 결과를 근거로 전략 판단, 자금/비중 제약, 승인 대기, 주문/체결 결과를 구분한다.
방문하지 않은 조건은 NOT_EVALUATED, 필요한 값 부족은 UNKNOWN, 과거 미기록은
NOT_CAPTURED다. 기록이 없다는 이유로 FALSE나 HOLD로 바꾸지 않는다. 이후 체결은
선택 cutoff 안의 정확히 연결된 사실만 반영한다. 준비 대기/승인 대기의
DECISION_DEFERRED는 새 판단·거절·알려진 거래소 체결을 뜻하지 않는다.

V1/V2 backtest는 기존 model-ledger 직렬화를 유지하며 새 diagnostic capture가 없다.
V3·paper·automation의 신규 기록과 과거 누락을 구분한다. 매수 이유는 엔진이
원래 평가 때 남긴 사실만 설명하며 LLM 복기·재평가로 채우거나 수익성 증명으로
확대하지 않는다. 서버가 구버전이면 필드 미제공과 배포 필요성을 명시한다.

계약: [판단·입력 보호](../../docs/recorded-decisions-and-input-lifetime-2026-10-24.md),
[판단 설명 스키마](../../docs/schema/recorded-decision-explanation.json),
[준비 대기 스키마](../../docs/schema/decision-preparation.json),
[승인 대기 스키마](../../docs/schema/admission-deferred-fact.json),
[paper selection 스키마](../../docs/schema/paper-review-query.json).

## 필요한 자료만 읽기

저장소 밖에서는 상대 경로 대신 실제 MCP 스키마(CLI 전용 도구는 `spot-lab tool-schema`)를 확인한다.

- 필드 해석: [데이터 사전](../../docs/data-dictionary.md), [result-query 스키마](../../docs/schema/mcp-result-query.json).
- 공유 회계: [summary](../../docs/schema/portfolio-result-summary.json), [contributions](../../docs/schema/portfolio-contributions.json), [regime timeline](../../docs/schema/portfolio-regime-timeline.json), [regime summary](../../docs/schema/portfolio-regime-summary.json).
- 수신·작업: [운영 가이드](../../docs/operator-guide.md), [수신기](../../scripts/python/download-export.py), [artifact 응답 스키마](../../docs/schema/artifact-query-result.json).
- 점검 근거: [공백 분류 기준](../../docs/upbit-maintenance.md).
