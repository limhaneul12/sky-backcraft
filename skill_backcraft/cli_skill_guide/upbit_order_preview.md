# upbit_order_preview

Deterministically preview and validate an order: tick rules, the 5,000 KRW minimum notional, fees, an
optional orderbook liquidity guard, instrument and warning rules, and a cryptographic intent digest.
It never sends anything.

Side effect: read.

## Example

```json
{"market": "KRW-BTC", "side": "bid", "ord_type": "price", "price": "10000"}
```

## Fields

| Field | Meaning |
|---|---|
| `side` | `bid` or `ask` |
| `ord_type` | `limit` (`price` and `volume`), `price` (market buy: `price` is the KRW amount), `market` (market sell: `volume`) |
| `price`, `volume` | decimal strings |
| `current_krw_balance`, `current_coin_balance` | optional decimal strings for balance checks |
| `stop_price`, `max_loss_krw` | stop-distance sizing, `limit` `bid` only and always both together (see below) |
| `check_instrument_rules` | `true` resolves the authoritative tick size and investment-warning status |
| `allow_investment_warning` | allow a `bid` preview on a warned market when instrument rules are checked |
| `check_orderbook` | `true` evaluates VWAP, spread and slippage on a live or REST orderbook |
| `max_spread_bps`, `max_estimated_slippage_bps` | 1 to 10,000; setting either turns the orderbook check on |
| `max_orderbook_age_seconds` | 1 to 300; 15 when a spread or slippage cap is active |

## Stop-distance sizing

A `limit` `bid` with `stop_price` and `max_loss_krw` sizes the volume from the risk. The loss per coin is
`price - stop_price` plus the 5 bps fee on entry and exit (`(price + stop_price) × 0.0005`), and the
volume is `max_loss_krw` divided by it, rounded down to 8 decimals. Without `volume` the sized volume
is used; an explicit `volume` must not exceed it. Refused when only one of the two is given, on `ask`
or non-limit orders, when `stop_price` is not below `price` or off the tick grid, when the stop is
closer than 15 bps of the price, or when the sized volume rounds to zero.

```json
{"market": "KRW-BTC", "side": "bid", "ord_type": "limit", "price": "100000000", "stop_price": "98000000", "max_loss_krw": "10000"}
```

## Notes

- The CLI lane has no account and cannot place orders. A real order goes through the MCP trading tools
  under the owner's grant.

Schema: [`schema/tools/upbit_order_preview.json`](schema/tools/upbit_order_preview.json).
