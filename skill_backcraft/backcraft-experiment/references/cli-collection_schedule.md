# `collection_schedule` — CLI 사용법

`collection_schedule`은 업비트 공개 완성 캔들을 주기적으로 수집하는 지속 스케줄을 만들고,
조회·일시중지·재개하고, 마켓별 신선도(freshness)를 판정한다(쓰기). 스케줄은 서버가 실행 중일 때만
동작하며, 성공한 수집마다 새 데이터셋이 생긴다(`last_success_dataset_id`). 그 데이터셋을 MCP
`dataset_query`로 확인하고 `plan_backtest`에 넣는다. 일회성 수집은 MCP `collect_data`를 쓴다.
스케줄이 소유한 수집·복구 job은 스케줄러가 재시도하므로 `job_control`로 직접 retry/cancel하지 않는다.

공개 MCP 목록에는 없다. `spot-lab call collection_schedule --request <파일 | ->`로 실행한다.

## action 요약

| action | 필수 필드 | 내용 |
|---|---|---|
| `create` | `request` | 새 스케줄. 아래 표 참고 |
| `get` | `schedule_id` | 현재 상태 |
| `list` | `offset`, `limit` | 목록, `next_offset`으로 이어 읽기 |
| `pause` / `resume` | `schedule_id` | 응답의 `mutation_outcome`(`APPLIED`/`NOT_APPLIED`)을 읽는다 |
| `freshness` | `schedule_id` | 선택 `probe_source`(기본 `false`): `true`면 실제 업비트를 조회해 소스 지연과 수집기 지연을 구분 |

`create.request` 필드와 한도(`contracts/schedule.rs`):

| 필드 | 한도 |
|---|---|
| `request_id` | 멱등 키 |
| `markets` | 1~3개, `KRW-<SYMBOL>` |
| `interval` | `m1/m5/m15/h1/h4/d1` |
| `lookback_bars` | 매 수집에서 다시 읽는 완성 봉 수 |
| `cadence_seconds` | 60~86,400 |
| `retry` | `{max_retries: 1~5, backoff_seconds: 60~3,600}` |
| `freshness_policy` (선택) | `{source_delay_seconds ≤ 86,400, grace_seconds ≤ 3,600, consecutive_gap_threshold 1~100}`, `source_delay_seconds ≥ grace_seconds`. 없으면 주기 기본값 |

활성 스케줄은 최대 8개다.

## 예제 1. `create`

```json
{
  "action": "create",
  "request": {
    "request_id": "skill-schedule-h1-001",
    "markets": ["KRW-BTC", "KRW-ETH"],
    "interval": "h1",
    "lookback_bars": 48,
    "cadence_seconds": 3600,
    "retry": {"max_retries": 3, "backoff_seconds": 120}
  }
}
```

```sh
spot-lab call collection_schedule --request schedule.json
```

응답(요약): `{"id":"schedule-9eeb87b1e61cec45aa0ce50f6e5e68a8ec574f445c4c82d81c5e96b17141ca1b","status":"active","recovery_state":"active","next_action_at":"2026-12-09T03:31:05.137Z","last_success_dataset_id":null,...}`

다음 단계: `get`으로 첫 수집 결과를 확인한다(첫 수집은 생성 직후 시작된다).

## 예제 2. `get`과 `freshness`

```sh
echo '{"action":"get","schedule_id":"schedule-9eeb87b1e61cec45aa0ce50f6e5e68a8ec574f445c4c82d81c5e96b17141ca1b"}' \
  | spot-lab call collection_schedule --request -
```

약 2초 뒤 실제 응답(요약):

```json
{"status":"active","recovery_state":"active",
 "last_success_boundary":"2026-12-09T03:00:00Z",
 "last_success_dataset_id":"dataset-9ec435a3105aa4742d65353ff2f5b886e61cbedbd489db0c3da414b5eb939097",
 "last_success_coverage":{"start":"2026-12-07T03:00:00Z","end":"2026-12-09T03:00:00Z"},
 "next_action_at":"2026-12-09T04:31:06.743Z","in_flight":null,"failure_class":null}
```

```sh
echo '{"action":"freshness","schedule_id":"schedule-9eeb87b1e61cec45aa0ce50f6e5e68a8ec574f445c4c82d81c5e96b17141ca1b"}' \
  | spot-lab call collection_schedule --request -
```

`markets[]` 항목(실제): `{"market":"KRW-BTC","state":"fresh","latest_completed_end":"2026-12-09T03:00:00Z","expected_end":"2026-12-09T03:00:00Z","age_seconds":0,"gap_count":0,"consecutive_missing":0,"missing":null,"state_reason":"latest completed boundary covers the expected boundary"}`.
최상위에는 `recovery_state`, `pending_gap`, `backfill_job_id`, `next_recovery_at`, `observed_at`이 있다.

다음 단계: `recovery_state`는 `active/degraded/recovery_wait/probing/backfilling/verifying_freshness/operator_required`
중 하나다. backfill job이 끝났다고 복구 완료로 보지 말고 `active`와 마켓별 `state`를 다시 확인한다.

## 예제 3. `pause` / `resume`

```sh
echo '{"action":"pause","schedule_id":"schedule-9eeb87b1e61cec45aa0ce50f6e5e68a8ec574f445c4c82d81c5e96b17141ca1b"}' \
  | spot-lab call collection_schedule --request -
```

실제 응답: `"status":"paused","mutation_outcome":"APPLIED"`. 이미 멈춘 스케줄에 다시 보내면
`"status":"paused","mutation_outcome":"NOT_APPLIED"`(종료 코드 0)다. `resume`도 같은 형식이다.
응답을 잃었으면 `get`으로 durable 상태를 먼저 확인한다. 새 스케줄을 만들어 우회하지 않는다.

## 자주 나는 오류

- `INVALID_CONFIG: collection schedule cadence_seconds must be in 60..=86400` (`code -32602`).
- `INVALID_CONFIG: collection schedule requires 1..=3 markets` (`code -32602`).
- 상장되지 않은 마켓(`KRW-NOTACOIN`)은 `create`가 성공한 뒤 첫 수집에서 막힌다. `get` 결과:
  `"status":"blocked","recovery_state":"operator_required","failure":{"code":"INVALID_CONFIG","message":"INVALID_CONFIG: unknown or non-KRW Upbit market KRW-NOTACOIN (validated against the live market catalog); check the symbol or pick a listed market"}`.
  원인을 고치고 사용자 범위 안에서 새 스케줄을 만들거나, 쓸모없는 스케줄은 삭제 경로
  (`resource_delete_preview` `{"kind":"schedule",...}`)로 정리한다.
- `INVALID_CONFIG: unknown collection schedule`: `schedule_id`가 없다. `list`로 찾는다.

## 스키마가 더 필요할 때

`spot-lab tool-schema collection_schedule --action create` (2,392 bytes). 전체 3,890 bytes.

## 안전 수칙

- 수집은 공개 시세만 쓴다. 계좌·주문과 무관하다.
- 일시 실패의 backoff·backfill은 스케줄러가 맡는다. 별도 `collect_data`로 같은 범위를 중복 수집하지 않는다.
- 단순 최신 경계 누락을 곧바로 true gap으로 단정하지 않는다. 필요할 때만 `probe_source:true`를 쓴다.
