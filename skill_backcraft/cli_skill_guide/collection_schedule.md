# collection_schedule

Persistent schedules that collect Upbit public completed candles on a cadence, with per-market
freshness. Each successful collection creates a new dataset (`last_success_dataset_id`).

Side effect: write. Schedules run only while the server runs. `freshness` with `probe_source:true`
reads Upbit.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `create` | `request` | new schedule; the first collection starts right away |
| `get` | `schedule_id` | current state |
| `list` | `limit`, `cursor` | schedules in `items` |
| `pause`, `resume` | `schedule_id` | read `mutation_outcome`: `APPLIED` or `NOT_APPLIED` (already in that state, exit 0) |
| `freshness` | `schedule_id`, optional `probe_source` | per-market freshness; `probe_source:true` asks Upbit to tell source delay from collector delay |

`create.request`:

| Field | Limit |
|---|---|
| `request_id` | idempotency key |
| `markets` | `KRW-<SYMBOL>` list |
| `interval` | `m1`, `m5`, `m15`, `h1`, `h4`, `d1` |
| `lookback_bars` | completed bars re-read on each collection |
| `cadence_seconds` | 60 to 86,400 |
| `retry` | `{max_retries: 1..5, backoff_seconds: 60..3600}` |
| `freshness_policy` | optional `{source_delay_seconds <= 86400, grace_seconds <= 3600, consecutive_gap_threshold 1..100}`, `source_delay_seconds >= grace_seconds`; interval defaults when absent |

At most 8 active schedules.

## Example

```json
{
  "action": "create",
  "request": {
    "request_id": "schedule-h1-001",
    "markets": ["KRW-BTC", "KRW-ETH"],
    "interval": "h1",
    "lookback_bars": 48,
    "cadence_seconds": 3600,
    "retry": {"max_retries": 3, "backoff_seconds": 120}
  }
}
```

A `get` some seconds later:

```text
{"status":"active","recovery_state":"active","last_success_boundary":"2026-12-09T03:00:00Z",
 "last_success_dataset_id":"dataset-9ec4…","last_success_coverage":{"start":"…","end":"…"},
 "next_action_at":"…","in_flight":null,"failure_class":null}
```

## Notes

- `recovery_state` is one of `active`, `degraded`, `recovery_wait`, `probing`, `backfilling`,
  `verifying_freshness`, `operator_required`. A finished backfill job is not recovery: re-check
  `active` and each market's `state` with `freshness`.
- A missing latest boundary is not yet a true gap. Use `probe_source:true` only when needed.
- The scheduler retries and backfills its own jobs. Do not retry or cancel them with `job_control`,
  and do not collect the same range again with `collect_data`.
- After a lost reply, read state with `get`; do not create a second schedule.
- An unlisted market passes `create` and then blocks the schedule at its first collection:
  `"status":"blocked","recovery_state":"operator_required"` with `INVALID_CONFIG: unknown or non-KRW Upbit
  market …`. Create a corrected schedule and delete the useless one through
  `resource_delete_preview` `{"kind":"schedule",…}`.

## Errors

- `INVALID_CONFIG: collection schedule cadence_seconds must be in 60..=86400`
- `INVALID_CONFIG: unknown collection schedule`: find the id with `list`.

Schema: [`schema/tools/collection_schedule.json`](schema/tools/collection_schedule.json),
or `backcraft tool-schema collection_schedule --action create`.
