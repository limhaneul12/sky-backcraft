# collect_data

Submit one bounded, durable collection job for Upbit public completed candles. The job stores an
immutable dataset that `plan_backtest` can name.

Side effect: write. Creates a job and, when it finishes, a dataset. Reads Upbit public REST.

## Example

```json
{
  "request_id": "collect-eth-h1-001",
  "markets": ["KRW-ETH"],
  "range": {"start": "2026-11-24T00:00:00Z", "end": "2026-12-08T00:00:00Z"},
  "data_resolution": "h1",
  "warmup_bars": 200,
  "completed_only": true
}
```

## Fields

| Field | Meaning |
|---|---|
| `markets` | 1 to 20 `KRW-<SYMBOL>` markets |
| `range` | `{start, end}` UTC, half-open `[start, end)` |
| `data_resolution` | `m1`, `m5`, `m15`, `h1`, `h4`, `d1` |
| `warmup_bars` | data-resolution bars before `range.start` (not decision bars) |
| `completed_only` | must be `true` |

Limits: 366 evaluation days and 200,000 rows per collection. `preflight_backtest` reports the same
limits.

## Notes

- The reply is a job. Poll [`job_control`](job_control.md) `get` until it is terminal and read the
  dataset id from its output, then inspect quality with [`dataset_query`](dataset_query.md).
- Warm-up is counted per stream: 20 `h4` bars are not 20 `h1` bars. Use the `required_warmup` that
  `policy_write` `compile_preview` reports, including other markets a policy reads.
- A dataset with blocking gaps is stored as `BLOCKED_DATA`. Upbit emits no candle for a minute with no
  trades. Those holes are kept as `ZERO_VOLUME` quality issues, never filled.
- For periodic collection use [`collection_schedule`](collection_schedule.md); do not collect the same
  range twice by hand.

Schema: [`schema/tools/collect_data.json`](schema/tools/collect_data.json).
