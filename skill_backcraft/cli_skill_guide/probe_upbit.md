# probe_upbit

Fetch a few completed candles from the fixed Upbit public quotation endpoint. Use it to check that the
market and interval answer before collecting.

Side effect: write. With `save_raw` (default `true`) the raw response is stored in the data root.

## Example

```json
{"market": "KRW-BTC", "interval": "m1", "count": 2}
```

## Fields

| Field | Meaning |
|---|---|
| `market` | default `KRW-BTC` |
| `interval` | `m1`, `m5`, `m15`, `h1`, `h4`, `d1`; default `h1` |
| `count` | 1 to 199 completed candles |
| `save_raw` | default `true`; `false` keeps nothing |

## Notes

- A probe is not a dataset. Use `collect_data` for data a backtest can name.
- The native `backcraft probe --no-save` does the same without a server.

Schema: [`schema/tools/probe_upbit.json`](schema/tools/probe_upbit.json).
