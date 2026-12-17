# `portfolio_overview` — MCP usage

`portfolio_overview` folds every LIVE and every PAPER session into one overview per mode: session counts,
P&L and closed-trade statistics. Read-only. The desktop portfolio view reads the same builder.

## Access

- Route: MCP with an OAuth grant that includes `trading:read` (`lab_status.scope.private_api` is
  `SCOPED_OAUTH_TRADING_READ` or `SCOPED_OAUTH_TRADING_READ_AND_CONTROL`), or the native desktop.
- CLI: `backcraft tools` and `backcraft tool-schema portfolio_overview` list it, but
  `backcraft call portfolio_overview` is refused by design (private trading reads are not served on the
  loopback CLI lane). The error is `CONFLICT` with `private Upbit account, order and control tools require
  the native desktop capability or an explicitly scoped OAuth trading grant`. Use the MCP route.

## Request

No arguments: `{}`. The server caches the result for 30 seconds and concurrent callers share one build, so
repeating the call sooner returns the same `as_of_utc`; do not poll it in a loop.

## Response (`PortfolioOverview`)

- `live` and `paper`: one `ModeOverview` each. **LIVE and PAPER are separate books; never add them together.**
  - `sessions_total`, `sessions_running`, `sessions_paused`, `sessions_needing_attention`.
  - `pnl`: `realized_krw`, `unrealized_krw`, `total_krw`, `unavailable_reason`. A sum is given only when every
    contributing session has the value; otherwise `null` with the reason.
  - `trades`: `closed`, `wins`, `losses`, `breakeven`, `win_rate_ratio`, `gross_profit_krw`,
    `gross_loss_krw` (absolute), `net_realized_krw`, `profit_factor`, `payoff_ratio`, `expectancy_krw`,
    `unavailable_reason`. Ratio fields are `{value, unit, unavailable_reason}` metrics.
- `partial`: `true` when at least one session could not be folded in; the totals cover the rest only.
- `roster_truncated`: `true` when more sessions exist than the bounded roster read (100 LIVE, 50 PAPER).
- `notes`: the basis of every number; read them before reporting.

Basis: all amounts are KRW and net of fees. A win is a closed trade with net > 0, a loss net < 0, breakeven
net = 0. Win rate, profit factor, payoff ratio and expectancy are derived once from raw totals folded across
sessions, never averaged per session. `pnl.realized_krw` includes partial exits of still-open positions while
`trades.net_realized_krw` covers closed round trips only, so the two can differ. LIVE trades are the
sessions' `0 -> >0 -> 0` episodes, excluding episodes touched by an external position release. PAPER realized
and unrealized are reported only when every market is flat, because paper fees are not allocated to open
positions.

## Reading the statistics

- Profit factor = gross profit ÷ gross loss (sum of winning net results ÷ absolute sum of losing net results).
  `null` with `NO_LOSING_EPISODES` when nothing lost; do not report it as infinite or as zero.
- Payoff ratio = average win ÷ average loss. Expectancy = net total ÷ closed trades.
- Never judge by win count or win rate alone. Example: 1 win of +5,000,000 KRW and 100 losses totalling
  −3,000,000 KRW gives win rate 1/101 = 0.99%, profit factor 5,000,000 ÷ 3,000,000 = 1.67 and payoff ratio
  5,000,000 ÷ (3,000,000 ÷ 100) = 166.67. The book made +2,000,000 KRW net despite losing 100 of 101 trades.
  The reverse also holds: a high win rate with a profit factor below 1 loses money.
- With `partial` or `roster_truncated`, state that the numbers cover only part of the book.

## Example

Shape derived from the contract; not executed while writing this page.

```json
{"as_of_utc":"2026-12-16T03:00:00Z",
 "live":{"sessions_total":2,"sessions_running":1,"sessions_paused":1,"sessions_needing_attention":0,
   "pnl":{"realized_krw":"2000000","unrealized_krw":"-15000","total_krw":"1985000","unavailable_reason":null},
   "trades":{"closed":101,"wins":1,"losses":100,"breakeven":0,
     "win_rate_ratio":{"value":"0.0099…","unit":"RATIO","unavailable_reason":null},
     "gross_profit_krw":"5000000","gross_loss_krw":"3000000","net_realized_krw":"2000000",
     "profit_factor":{"value":"1.666…","unit":"RATIO","unavailable_reason":null},
     "payoff_ratio":{"value":"166.66…","unit":"RATIO","unavailable_reason":null},
     "expectancy_krw":{"value":"19801.98…","unit":"KRW","unavailable_reason":null},
     "unavailable_reason":null}},
 "paper":{"…":"same shape, separate book"},
 "partial":false,"roster_truncated":false,"notes":["All amounts are KRW and net of fees. …"]}
```

## Safety rules

- Read-only. Do not present paper results as live performance, and do not sum the two books.
- Per-session detail lives in `automation_session_query` (`performance`, `trade_episodes`) and
  `paper_session_query`.
