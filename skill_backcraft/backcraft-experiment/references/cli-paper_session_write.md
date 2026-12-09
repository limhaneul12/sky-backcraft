# `paper_session_write` — CLI 사용법

`paper_session_write`는 실시간 모의투자(paper) 세션을 만들고 시작하거나(`start`), 일시중지·재개·
정지한다(쓰기). 세션은 업비트 공개 WebSocket으로 완성 봉을 받고, 끊기거나 재시작되면 누락 구간을
REST로 인과적으로 보충한 뒤 WebSocket으로 돌아간다. 체결은 가상 계좌의 시뮬레이션이며 실제
주문·계좌와 무관하다(`"mode":"SIMULATED"`). 실계좌 자동매매는 MCP의 `automation_session_write`
(`LIVE` 전용)이고 이 도구와 섞지 않는다. `automation_session_write`로 `MOCK` 모드를 시작하지 않는다.

선행 조건: 정책 참조 `{policy_id, revision_id, definition_digest}`(`policy_write`/`policy_query`).
시작 가능한 주기·한도·내장 정책 목록은 MCP `paper_session_query`(`start_options`)로 읽는다.
시작 후 상태·이벤트는 MCP `paper_session_query`(`get`/`events`/`review_events`/`request`)로, 저장된
판단 복기는 `paper_review_query`(backcraft-results의 `references/cli-paper_review_query.md`)로 본다.

공개 MCP 목록에는 없다. `spot-lab call paper_session_write --request <파일 | ->`로 실행한다.

## action 요약

| action | 필수 필드 | 내용 |
|---|---|---|
| `start` | `request_id`, `policy_ref`, `decision_interval`, `execution_resolution`, `latency_ms`, `execution`, `markets` | 새 세션 생성과 시작 |
| `pause` / `resume` / `stop` | `request_id`, `session_id`, `expected_sequence` | 상태 변경. `stop`은 되돌릴 수 없다 |

- `markets[]`: 1~3개. 각 항목 `{market, initial_cash, costs, market_rules}`. `market_rules`는
  `{"kind":"SIMULATED_SCENARIO", assumption_label, min_notional, quantity_step, ticks}`만 받는다.
- `execution`: `NEXT_BAR_OPEN`(`participation_cap`), `PASSIVE_BUY`, `PASSIVE_LIMIT`.
- `start_options`의 한도(실측): `active_sessions` 8, `markets_per_session` 3,
  `recovery_bars_per_market_interval` 199. 정책별 시작 가능 여부는 `policy_options[].supported`와
  `unavailable_reason`으로 확인한다.
- `request_id`: 같은 ID·같은 내용은 처음 영수증을 `"outcome":"REPLAYED"`로 돌려준다. 같은 ID에 다른
  내용은 `CONFLICT`.
- `expected_sequence`: 세션의 현재 `sequence`와 같아야 한다(CAS). 직전 `get` 또는 마지막 영수증의
  `sequence`를 쓴다.
- 요청에 `mode` 필드는 없다. 이 도구로는 실거래를 시작할 수 없다(`mode`를 넣으면 `unknown field`).

## 예제 1. `start`

```json
{
  "action": "start",
  "request_id": "skill-paper-start-001",
  "policy_ref": {
    "policy_id": "policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9",
    "revision_id": "policy-revision-d473913dde6ecf79d024f4b17ccc89ad5a8e3c3a88652a1c8412dbfc56748d39",
    "definition_digest": "939ad37d4df8322948b8a545c208e22c8b1339fbe0f759756524065a85d951fb"
  },
  "decision_interval": "h1",
  "execution_resolution": "h1",
  "latency_ms": 0,
  "execution": {"kind": "NEXT_BAR_OPEN", "participation_cap": "0.01"},
  "markets": [
    {
      "market": "KRW-BTC",
      "initial_cash": "1000000",
      "costs": {
        "buy_fee_bps": "5", "sell_fee_bps": "5", "maker_fee_bps": "5",
        "half_spread_bps": "0", "slippage_bps": "2", "impact_bps": "0",
        "assumption_label": "예시 시나리오: 수수료 5bp, 슬리피지 2bp 가정"
      },
      "market_rules": {
        "kind": "SIMULATED_SCENARIO",
        "assumption_label": "예시 시나리오: 최소주문 5000 KRW, 호가단위 1000 KRW",
        "min_notional": "5000",
        "quantity_step": "0.00000001",
        "ticks": [{"lower_bound": "0", "tick": "1000"}]
      }
    }
  ]
}
```

```sh
spot-lab call paper_session_write --request paper-start.json
```

실제 응답(요약):

```json
{"receipt":{"action":"start","outcome":"APPLIED","request_id":"skill-paper-start-001","sequence":0,
            "session_id":"paper-session-a60539acbc42764a948d298269302b92027da5117297f06a85393016678bb609"},
 "session":{"state":"RUNNING","mode":"SIMULATED","sequence":0,"event_count":0,
            "markets":[{"market":"KRW-BTC","cash_total":"1000000","quantity":"0","freshness":"OFFLINE",
                        "last_finalized_candle_at":null,"benchmark_null_reason":"INSUFFICIENT_HISTORY",
                        "verification":{"status":"PASS","reason":"PAPER_INDEPENDENT_VERIFICATION_PASS; ..."}}]}}
```

다음 단계: `receipt.session_id`와 `receipt.sequence`를 보관한다. 시작 직후에는 `freshness`가
`OFFLINE`이고 첫 완성 봉 뒤에 `LIVE`가 된다. 실측으로 `m1` 세션은 약 1분 뒤 `get`에서
`"freshness":"LIVE"`, `sequence` 1이 됐다. 이후 체결·손익은 실제 시세에 따라 달라지므로 이
문서에 결과를 싣지 않는다(요청은 서버가 수락함, 실제 체결 결과는 이 문서의 근거가 아니다).

## 예제 2. `pause` → `resume` → `stop`

```json
{"action":"pause","request_id":"skill-paper-pause-001","session_id":"paper-session-a60539acbc42764a948d298269302b92027da5117297f06a85393016678bb609","expected_sequence":0}
```

실제 영수증: `{"action":"pause","outcome":"APPLIED","expected_sequence":0,"sequence":1,...}`, 세션 `state` `PAUSED`.
`resume`(`expected_sequence:1`) → `sequence` 2, `RUNNING`. `stop`(`expected_sequence:2`) → `sequence` 3,
`STOPPED`, `stopped_at` 기록. 같은 `pause` 요청을 다시 보내면 `"outcome":"REPLAYED"`와 원래
`sequence` 1이 돌아오고 세션 상태는 바뀌지 않는다.

다음 단계: 응답을 잃었으면 같은 `request_id`로 다시 보내거나 MCP `paper_session_query`
(`request`, `request_id`)로 영수증을 읽는다. 새 `request_id`로 같은 변경을 중복 제출하지 않는다.

## 외부 `source_market` 정책

KRW-BTC h4 지표를 참조하는 KRW-ETH 정책(`decision_interval:"m15"`)으로 `start`하면 서버가
수락한다(`"outcome":"APPLIED"`, `RUNNING`). 세션은 참조 마켓의 `(source_market, source_interval)`
완성 봉 피드를 함께 구독하고, 참조 봉이 아직 오지 않았으면 그 결정을 보류한다. 업비트는 거래가
없는 구간에 캔들을 만들지 않으므로 참조 마켓에 빈 구간이 생기면 부재 증명을 기다리고, 중간 누락이
확인되면 `RECOVERY_REQUIRED`(`FeedGap`)로 멈춘다. 유동성이 얕은 마켓을 참조로 쓰면 자주 멈출 수
있다. paper shadow 재생은 이런 정책을 거절하고, 리뷰 감사의 소스 지표 대조는 `Unsupported`로 보고한다.

## 자주 나는 오류

- `CONFLICT: paper session sequence conflict for paper-session-…: expected 999, current 0`:
  `get`으로 현재 `sequence`를 읽고 새 `request_id`로 다시 보낸다(힌트 문구의 `policy_query`·
  `expected_parent_revision_id`는 이 도구와 무관하다).
- `CONFLICT: request_id skill-paper-start-m1-001 was already used for a different paper_session_write payload`
  (`offending_field: request_id`): 새 `request_id`를 쓴다.
- `CONFLICT: cannot apply Resume to paper session … in state Stopped`: 정지한 세션은 재개할 수 없다.
- `INPUT_HASH_MISMATCH: policy reference definition digest mismatch`: `definition_digest`가 revision과
  다르다. `policy_query`(`get`)의 값을 그대로 쓴다.
- `INVALID_CONFIG: paper session requires 1..=3 markets`.
- `unknown field \`mode\`, expected one of \`request_id\`, \`policy_ref\`, ...` (`code -32602`).

## 스키마가 더 필요할 때

`spot-lab tool-schema paper_session_write --action start` (6,709 bytes). `pause`/`resume`/`stop`은
각각 약 0.8 KB, 전체 8,131 bytes.

## 안전 수칙

- 모의 세션이며 실주문을 만들지 않는다. 결과를 실계좌 성과로 보고하지 않는다.
- 세션 시작·정지는 사용자가 요청한 범위에서만 한다. `stop`은 되돌릴 수 없다.
- 실거래 시작이나 `live_order_control` 변경을 이 도구로 대신하지 않는다.
