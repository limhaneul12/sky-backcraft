# dataset_query

List dataset ids, read one bounded page of an immutable dataset snapshot, or page its quality issues
aggregated by UTC date, market, kind and severity.

Side effect: read.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `list` | `limit`, `cursor` | dataset ids |
| `get` | `dataset_id`, `limit`, `cursor` | one bounded page of the snapshot |
| `quality_summary` | `dataset_id`, `limit`, `cursor` | quality issues aggregated by date, market, kind and severity |

## Example

```json
{"action": "list"}
```

## Notes

- `limit` defaults to 50. Send `next_cursor` back as `cursor`; `offset` is its older name.
- A dataset is `READY` or `BLOCKED_DATA`. Interior no-trade holes stay `READY` with `ZERO_VOLUME` /
  `WARNING` issues. A recorded hole inside a backtest's execution window blocks that model at plan time,
  so check the issues before choosing a range.
- Delete a dataset with `resource_delete_preview` `{"kind":"dataset",…}`.

Schema: [`schema/tools/dataset_query.json`](schema/tools/dataset_query.json).
