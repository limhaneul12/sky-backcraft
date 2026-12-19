# `collection_schedule` — CLI usage

`collection_schedule` creates persistent schedules that periodically collect Upbit public completed candles,
queries, pauses and resumes them, and judges per-market freshness (writes). Schedules run only while the server
is running, and each successful collection creates a new dataset (`last_success_dataset_id`). Check that dataset with MCP
`dataset_query` and put it into `plan_backtest`. For one-off collection use MCP `collect_data`.
Schedule-owned collection and recovery jobs are retried by the scheduler, so do not retry/cancel them directly with `job_control`.

Not in the public MCP list. Run with `backcraft call collection_schedule --request <file | ->`.

## Action summary

| action | Required fields | Content |
|---|---|---|
| `create` | `request` | new schedule. See table below |
| `get` | `schedule_id` | current state |
| `list` | `limit` (optional, default 50), `cursor` | list in `items`; send `next_cursor` back as `cursor` until it is `null` |
| `pause` / `resume` | `schedule_id` | read the response's `mutation_outcome` (`APPLIED`/`NOT_APPLIED`) |
| `freshness` | `schedule_id` | optional `probe_source` (default `false`): `true` queries real Upbit to distinguish source delay from collector delay |

`create.request` fields and limits (`contracts/schedule.rs`):

| Field | Limit |
|---|---|
| `request_id` | idempotency key |
| `markets` | 1~3, `KRW-<SYMBOL>` |
| `interval` | `m1/m5/m15/h1/h4/d1` |
| `lookback_bars` | number of completed bars re-read on each collection |
| `cadence_seconds` | 60~86,400 |
| `retry` | `{max_retries: 1~5, backoff_seconds: 60~3,600}` |
| `freshness_policy` (optional) | `{source_delay_seconds ≤ 86,400, grace_seconds ≤ 3,600, consecutive_gap_threshold 1~100}`, `source_delay_seconds ≥ grace_seconds`. If absent, interval defaults |

At most 8 active schedules.

## Example 1. `create`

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
backcraft call collection_schedule --request schedule.json
```

Response (summary): `{"id":"schedule-9eeb87b1e61cec45aa0ce50f6e5e68a8ec574f445c4c82d81c5e96b17141ca1b","status":"active","recovery_state":"active","next_action_at":"2026-12-09T03:31:05.137Z","last_success_dataset_id":null,...}`

Next step: check the first collection result with `get` (the first collection starts right after creation).

## Example 2. `get` and `freshness`

```sh
echo '{"action":"get","schedule_id":"schedule-9eeb87b1e61cec45aa0ce50f6e5e68a8ec574f445c4c82d81c5e96b17141ca1b"}' \
  | backcraft call collection_schedule --request -
```

Actual response about 2 seconds later (summary):

```json
{"status":"active","recovery_state":"active",
 "last_success_boundary":"2026-12-09T03:00:00Z",
 "last_success_dataset_id":"dataset-9ec435a3105aa4742d65353ff2f5b886e61cbedbd489db0c3da414b5eb939097",
 "last_success_coverage":{"start":"2026-12-07T03:00:00Z","end":"2026-12-09T03:00:00Z"},
 "next_action_at":"2026-12-09T04:31:06.743Z","in_flight":null,"failure_class":null}
```

```sh
echo '{"action":"freshness","schedule_id":"schedule-9eeb87b1e61cec45aa0ce50f6e5e68a8ec574f445c4c82d81c5e96b17141ca1b"}' \
  | backcraft call collection_schedule --request -
```

A `markets[]` entry (actual): `{"market":"KRW-BTC","state":"fresh","latest_completed_end":"2026-12-09T03:00:00Z","expected_end":"2026-12-09T03:00:00Z","age_seconds":0,"gap_count":0,"consecutive_missing":0,"missing":null,"state_reason":"latest completed boundary covers the expected boundary"}`.
The top level has `recovery_state`, `pending_gap`, `backfill_job_id`, `next_recovery_at`, `observed_at`.

Next step: `recovery_state` is one of `active/degraded/recovery_wait/probing/backfilling/verifying_freshness/operator_required`.
Do not treat a finished backfill job as recovery complete; re-check `active` and per-market `state`.

## Example 3. `pause` / `resume`

```sh
echo '{"action":"pause","schedule_id":"schedule-9eeb87b1e61cec45aa0ce50f6e5e68a8ec574f445c4c82d81c5e96b17141ca1b"}' \
  | backcraft call collection_schedule --request -
```

Actual response: `"status":"paused","mutation_outcome":"APPLIED"`. Sending it again to an already paused schedule gives
`"status":"paused","mutation_outcome":"NOT_APPLIED"` (exit code 0). `resume` has the same shape.
If the response was lost, first check durable state with `get`. Do not work around it by creating a new schedule.

## Common errors

- `INVALID_CONFIG: collection schedule cadence_seconds must be in 60..=86400` (`code -32602`).
- `INVALID_CONFIG: collection schedule requires 1..=20 markets` (`code -32602`).
- An unlisted market (`KRW-NOTACOIN`) passes `create`, then is blocked on the first collection. `get` result:
  `"status":"blocked","recovery_state":"operator_required","failure":{"code":"INVALID_CONFIG","message":"INVALID_CONFIG: unknown or non-KRW Upbit market KRW-NOTACOIN (validated against the live market catalog); check the symbol or pick a listed market"}`.
  Fix the cause and create a new schedule within the user's scope, or clean up a useless schedule through the delete path
  (`resource_delete_preview` `{"kind":"schedule",...}`).
- `INVALID_CONFIG: unknown collection schedule`: no such `schedule_id`. Find it with `list`.

## When you need more schema

`backcraft tool-schema collection_schedule --action create` (2,392 bytes). Full 3,890 bytes.

## Safety rules

- Collection uses only public market data. It is unrelated to accounts and orders.
- The scheduler handles backoff and backfill for transient failures. Do not duplicate-collect the same range with a separate `collect_data`.
- Do not immediately conclude a true gap from a simple missing latest boundary. Use `probe_source:true` only when needed.
