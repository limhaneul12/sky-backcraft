# market_microstructure_query

Upbit public orderbook depth, recent trade ticks, a trade-tape summary and an optional exact-decimal
VWAP and slippage estimate for one market.

Side effect: read. Reads the realtime feed or Upbit public REST.

## Example

```json
{"market": "KRW-BTC", "orderbook_levels": 15, "trade_limit": 20}
```

## Fields

| Field | Meaning |
|---|---|
| `market` | default `KRW-BTC` |
| `orderbook_levels` | default 15 |
| `trade_limit` | default 50 |
| `source` | `realtime_or_rest`, `realtime_only` or `rest_only` |
| `estimate_side` | `BID` or `ASK`, with `estimate_notional_krw` or `estimate_volume` (decimal strings) for a liquidity estimate |

## Notes

- Read-only market data; it is unrelated to accounts and orders. Use `upbit_order_preview` to check an order against the same book.

Schema: [`schema/tools/market_microstructure_query.json`](schema/tools/market_microstructure_query.json).
