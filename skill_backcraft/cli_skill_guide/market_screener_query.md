# market_screener_query

Rank all listed Upbit `KRW-*` spot markets by 24h quote turnover, 24h signed change rate, intraday
high-to-low volatility range (bps), or optional live/REST top-of-book spread.

Side effect: read. Reads Upbit public quotation endpoints (`v1/market/all`, `v1/ticker`, and optionally `v1/orderbook`).

## Example

```json
{"limit": 20, "sort_by": "acc_trade_price24h_desc"}
```

```json
{"limit": 15, "sort_by": "intraday_range_bps_desc", "include_orderbook_spread": true, "min_acc_trade_price_24h_krw": "10000000000", "max_spread_bps": "20"}
```

## Fields

| Field | Meaning |
|---|---|
| `limit` | 1 to 100, default 20 (capped at 30 when `include_orderbook_spread`, `max_spread_bps`, or `sort_by: "spread_bps_asc"` is used) |
| `sort_by` | `acc_trade_price24h_desc` (default), `change_rate_desc`, `change_rate_asc`, `intraday_range_bps_desc`, or `spread_bps_asc` |
| `include_caution` | `false` (default) drops markets with an active investment warning or any Upbit market caution flag |
| `include_orderbook_spread` | `true` adds live WS / REST top-of-book `spread_bps`, `best_bid_krw`, and `best_ask_krw` |
| `min_acc_trade_price_24h_krw` | optional decimal string minimum 24h KRW quote turnover filter |
| `max_spread_bps` | optional decimal string maximum spread in basis points (implies orderbook enrichment, requires `limit <= 30`) |

Schema: [`schema/tools/market_screener_query.json`](schema/tools/market_screener_query.json).
