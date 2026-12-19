# `portfolio_backtest` — CLI usage

`portfolio_backtest` runs a shared-capital portfolio backtest that trades several markets from one shared cash pool
(`create`, write: creates a job and a portfolio run) and reads its results
(`get`/`facts`/`list`). The input is a plan frozen with `capital_mode:"SHARED_PORTFOLIO"`
(backcraft-experiment's `references/cli-plan_backtest.md`). `create` returns a job, so get the `run_id` from the terminal
output via MCP `job_control` (`get`). Read research projections through MCP `result_query`
`portfolio_summary`/`portfolio_equity`/`portfolio_allocations`/`portfolio_contributions`/
`regime_timeline`/`regime_summary`.

Not in the public MCP list. Run with `backcraft call portfolio_backtest --request <file | ->`.

## Action summary

| action | Required fields | Content |
|---|---|---|
| `create` | `request` | Submit a portfolio run; returns a job |
| `get` | `run_id` | Status, totals (`totals`), benchmarks (`benchmarks`) |
| `facts` | `run_id`, `kind`, `limit` (optional), `cursor` | `kind`: `intent`/`fill`/`rejection`/`mark`, `limit` 1~500 |
| `list` | `limit` (optional), `cursor` | Portfolio run ID list in `items` |

`create.request` fields:

| Field | Content |
|---|---|
| `request_id` | Idempotency key |
| `plan_id`, `input_digest` | Exactly as returned by `plan_backtest` |
| `portfolio.initial_cash` | Decimal string |
| `portfolio.assets[]` | `{market, max_weight}`. Must equal the plan's markets, with exactly one admitted strategy per market |
| `portfolio.risk` | `max_gross_exposure`, `min_cash_weight`, `drawdown_stop` (0 = off). gross + min cash ≤ 1 |
| `portfolio.arbitration` | `PRIORITY` (declaration order), `PRO_RATA`, `SCORE_RANKED` |
| `regime` (optional) | `{classifier, rules}` |
| `split_at_utc` (optional) | Interior close of the shared `decision_interval` grid. Runs as two segments in the same run, carrying cash, intents and state |

- At most 20 markets, at most 100,000 run events (`contracts/portfolio.rs`).
- Plan constraints: `latency_ms` 0, passive fills (`PASSIVE_BUY`/`PASSIVE_LIMIT`) not allowed (`result_query(action="portfolio_summary")` discloses these explicitly under `execution_constraints`: `fill_model: "NEXT_BAR_OPEN"`, `configured_latency_bars: 0`, `passive_limit_supported: false`). `protection` is supported.
- `regime.classifier`: `revision` (1~64 chars), `sma_long`, `sma_short`, `sma_mid`, `slope_lookback`,
  `vol_lookback`, `atr_lookback` (each 2~5,000), optional `high_vol_annualized`/`low_vol_annualized`.
  Ordering condition is **`sma_long ≥ sma_short ≥ sma_mid`**. Despite the name, `sma_mid` is the shortest window
  (built-in dashboard classifier: long 30, short 20, mid 10).
- `regime.rules`: each of `trend_up`, `trend_down`, `chop`, `unknown` is `{"kind":"ENABLED"}`,
  `{"kind":"DISABLED"}`, `{"kind":"REDUCED_EXPOSURE","max_weight":"0.2"}` or `ADAPTIVE_V1`
  (`entry`, `position`, `risk_budget`, `hysteresis_bars`, `min_dwell_bars`). Intervals before warmup completes follow the
  `unknown` rule.

## Example 1. Shared-capital plan → `create`

Plan: took the `spec` from `cli-plan_backtest.md`, changed it to `"markets":["KRW-BTC","KRW-ETH"]`,
`"capital_mode":"SHARED_PORTFOLIO"` and `policy_selections` with a single S2 policy, and submitted it to `plan_backtest`.
Actual response: `id` `plan-b316c6284031abf77a9f62c5cff73693b232b602706ab049f98aa967e918f193`,
`input_digest` `c3b5f443c89a8522b326b9664d9c6cf2ad90c2003d603b09050f35c3962dc794`, both markets `ELIGIBLE`.

```json
{
  "action": "create",
  "request": {
    "request_id": "skill-portfolio-btc-eth-001",
    "plan_id": "plan-b316c6284031abf77a9f62c5cff73693b232b602706ab049f98aa967e918f193",
    "input_digest": "c3b5f443c89a8522b326b9664d9c6cf2ad90c2003d603b09050f35c3962dc794",
    "portfolio": {
      "initial_cash": "10000000",
      "assets": [
        {"market": "KRW-BTC", "max_weight": "0.6"},
        {"market": "KRW-ETH", "max_weight": "0.4"}
      ],
      "risk": {"max_gross_exposure": "0.9", "min_cash_weight": "0.1", "drawdown_stop": "0.2"},
      "arbitration": "PRIORITY"
    },
    "regime": {
      "classifier": {
        "revision": "skill-example-regime-v1",
        "sma_long": 48, "sma_short": 24, "sma_mid": 12,
        "slope_lookback": 3, "vol_lookback": 24, "atr_lookback": 14,
        "high_vol_annualized": null, "low_vol_annualized": null
      },
      "rules": {
        "trend_up": {"kind": "ENABLED"},
        "trend_down": {"kind": "DISABLED"},
        "chop": {"kind": "REDUCED_EXPOSURE", "max_weight": "0.2"},
        "unknown": {"kind": "DISABLED"}
      }
    }
  }
}
```

```sh
backcraft call portfolio_backtest --request portfolio.json
```

The response is the job (no wrapper): `{"id":"job-21bd4dcc9aeb9c87453604b0e293e8fbda8b2aab0b5da559f799aa5f813caba8","payload":{"kind":"PORTFOLIO_BACKTEST",...},"attempts":[{"state":{"state":"QUEUED",...}}],...}`.

```sh
echo '{"action":"get","job_id":"job-21bd4dcc9aeb9c87453604b0e293e8fbda8b2aab0b5da559f799aa5f813caba8"}' \
  | backcraft call job_control --request -
```

Terminal state (actual): `{"state":"COMPLETED","output":{"kind":"PORTFOLIO","run_id":"run-00047cfe8f5a0d0a13fc9661608c3dd74a77d2960ab0f95a26c5143dcd4855b0"}}`.

## Example 2. `get`

```sh
echo '{"action":"get","run_id":"run-00047cfe8f5a0d0a13fc9661608c3dd74a77d2960ab0f95a26c5143dcd4855b0"}' \
  | backcraft call portfolio_backtest --request -
```

Actual response (abridged):

```json
{"status":"completed","fact_count":577,"error":null,
 "totals":{"terminal_equity":"9463588.30335254168200000000","total_return":"-0.05364116966474583180",
   "max_drawdown":"0.0639978976745375724635431869","turnover":"6.9736332816156636",
   "total_fees":"34868.16640807831800000000","price_cost_drag":"9038.1739793800000000",
   "exposure_seconds":327600,"rejected_signals":97,
   "rejection_reasons":{"ASSET_WEIGHT_CAP":53,"GROSS_EXPOSURE_CAP":40,"MIN_NOTIONAL":4}},
 "benchmarks":[{"kind":"CASH","market":null,"total_return":"0","max_drawdown":"0","terminal_equity":"10000000"},
   {"kind":"BUY_AND_HOLD","market":"KRW-BTC","total_return":"-0.2330689663409856429612288287",...},
   {"kind":"BUY_AND_HOLD","market":"KRW-ETH","total_return":"-0.1630295250320924261874197689",...},
   {"kind":"STATIC_ALLOCATION","market":null,"total_return":"-0.1980492456865390345743242988",...}]}
```

Next: do not judge by return alone. Look at MDD, turnover, rejection reason distribution and difference vs benchmarks
together. A rejected signal is not a failure but a record of a capital constraint.

## Example 3. `facts` and `list`

```sh
echo '{"action":"facts","run_id":"run-00047cfe8f5a0d0a13fc9661608c3dd74a77d2960ab0f95a26c5143dcd4855b0","kind":"rejection","offset":0,"limit":2}' \
  | backcraft call portfolio_backtest --request -
```

Actual response: `[{"decision_time":"2026-11-26T02:00:00Z","event_seq":55,"market":"KRW-BTC","reason":"ASSET_WEIGHT_CAP","requested_notional":"3995800.45769997769600000000","side":"BUY","target_weight":"1"}, {...}]`
(Returns `{items, returned_count, total_count, next_cursor}`. Send `next_cursor` back as `cursor`; `null` means the end.)

`{"action":"list","limit":5}` → `{"items":["run-00047cfe8f5a…"],"returned_count":1,"total_count":1,"next_cursor":null}`. Find shared runs that do not appear in the regular runs
history here.

## Common errors

- `INVALID_CONFIG: classifier requires sma_long >= sma_short >= sma_mid`: see the ordering condition above.
- `INVALID_CONFIG: max_gross_exposure plus min_cash_weight must not exceed one`.
- `INPUT_HASH_MISMATCH: submitted plan digest mismatch` (`offending_field: input_digest`): use the plan response value as is.
- Submitting an independent-model plan: `create` succeeds but the job ends `FAILED`:
  `INVALID_CONFIG: the portfolio runner requires SHARED_PORTFOLIO capital mode on the frozen plan`.
  Do not treat a successful submission as completion; confirm with `job_control` (`get`).
- `INVALID_CONFIG: portfolio fact page must be in 1..=500`.

## When you need more schema

`backcraft tool-schema portfolio_backtest --action create` (8,502 bytes). Full schema 9,575 bytes.

## Safety rules

- This is a simulation. Do not report combined independent-model results as a shared portfolio return.
- Do not change a regime gate or classifier parameters the user froze. The full classifier parameters
  are part of identity, so do not treat a matching `revision` string alone as the same classification.
