# history_query

Page the durable run history or job history with stable opaque cursors.

Side effect: read.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `runs` | `limit`, `cursor` | runs, with their ids for `result_query` |
| `jobs` | `limit`, `cursor` | jobs, with their ids for `job_control` |

## Example

```json
{"action": "runs", "limit": 20}
```

## Notes

- `limit` defaults to 50. Send `next_cursor` back unchanged as `cursor`; it is an object, not a number.
- Shared-capital portfolio runs are listed by [`portfolio_backtest`](portfolio_backtest.md) `list`.
- Runs that used one policy revision: `policy_query` `runs`.

Schema: [`schema/tools/history_query.json`](schema/tools/history_query.json).
