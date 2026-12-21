# market_catalog_query

The full Upbit `KRW-*` spot market catalog with Korean/English search, investment-warning and caution
flags, and optional authoritative orderbook tick rules.

Side effect: read. Reads Upbit public endpoints.

## Example

```json
{"limit": 50}
```

## Fields

| Field | Meaning |
|---|---|
| `search` | Korean or English name or symbol, up to 64 characters |
| `markets` | exact `KRW-<SYMBOL>` list |
| `include_instruments` | `true` adds tick-size rules from the orderbook endpoint (at most 30 markets per call) |
| `exclude_investment_warnings` | drop markets under an active investment warning |
| `limit` | 1 to 500, default 250 |

## Notes

- Use it to validate a symbol before `collect_data` or `collection_schedule`. An unlisted market passes
  `collection_schedule create` and is only blocked at its first collection.

Schema: [`schema/tools/market_catalog_query.json`](schema/tools/market_catalog_query.json).
