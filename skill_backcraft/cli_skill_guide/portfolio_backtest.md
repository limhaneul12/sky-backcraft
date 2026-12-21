# portfolio_backtest

Run a shared-capital portfolio backtest that trades several markets from one cash pool, and read its
results. The input is a plan frozen with `capital_mode:"SHARED_PORTFOLIO"` by
[`plan_backtest`](plan_backtest.md).

Side effect: write (`create` submits a job and a portfolio run); `get`, `facts`, `list` read.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `create` | `request` | submit a portfolio run; replies with the job |
| `get` | `run_id` | status, `totals`, `benchmarks` |
| `facts` | `run_id`, `kind`, `limit`, `cursor` | `kind`: `intent`, `fill`, `rejection`, `mark`; `limit` 1..500 |
| `list` | `limit`, `cursor` | portfolio run ids; these runs are not in `history_query` `runs` |

`create.request`:

| Field | Content |
|---|---|
| `request_id` | idempotency key |
| `plan_id`, `input_digest` | verbatim from `plan_backtest` |
| `portfolio.initial_cash` | decimal string |
| `portfolio.assets[]` | `{market, max_weight}`; exactly the plan's markets, one admitted strategy per market |
| `portfolio.risk` | `max_gross_exposure`, `min_cash_weight`, `drawdown_stop` (`0` = off); gross + min cash ≤ 1 |
| `portfolio.arbitration` | `PRIORITY` (declaration order), `PRO_RATA`, `SCORE_RANKED` |
| `regime` | optional `{classifier, rules}` |
| `split_at_utc` | optional interior close of the shared decision grid; cash, pending intents, policy and regime state continue into the second segment of the same run |

- At most 20 markets and 100,000 run events. The plan must have `latency_ms` 0 and no passive fills
  (`PASSIVE_BUY`/`PASSIVE_LIMIT`); `protection` is supported. `result_query` `portfolio_summary` shows
  these under `execution_constraints`.
- `regime.classifier`: `revision` (1..64 characters), `sma_long`, `sma_short`, `sma_mid`,
  `slope_lookback`, `vol_lookback`, `atr_lookback` (each 2..5000), optional `high_vol_annualized`,
  `low_vol_annualized`. Order: `sma_long ≥ sma_short ≥ sma_mid`; despite its name `sma_mid` is the
  shortest window.
- `regime.rules`: `trend_up`, `trend_down`, `chop`, `unknown`, each `{"kind":"ENABLED"}`,
  `{"kind":"DISABLED"}`, `{"kind":"REDUCED_EXPOSURE","max_weight":"0.2"}` or `ADAPTIVE_V1` (`entry`,
  `position`, `risk_budget`, `hysteresis_bars`, `min_dwell_bars`). Bars before the classifier is warm
  follow `unknown`.

## Example

```json
{
  "action": "create",
  "request": {
    "request_id": "portfolio-btc-eth-001",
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
        "revision": "example-regime-v1",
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

The reply is the job. Poll `job_control` `get` until
`{"state":"COMPLETED","output":{"kind":"PORTFOLIO","run_id":"run-…"}}`, then `get`:

```text
{"status":"completed","fact_count":577,"error":null,
 "totals":{"terminal_equity":"9463588.30…","total_return":"-0.0536…","max_drawdown":"0.0639…","turnover":"6.97…",
           "total_fees":"34868.16…","price_cost_drag":"9038.17…","exposure_seconds":327600,"rejected_signals":97,
           "rejection_reasons":{"ASSET_WEIGHT_CAP":53,"GROSS_EXPOSURE_CAP":40,"MIN_NOTIONAL":4}},
 "benchmarks":[{"kind":"CASH",...},{"kind":"BUY_AND_HOLD","market":"KRW-BTC",...},{"kind":"STATIC_ALLOCATION",...}]}
```

## Notes

- Judge with drawdown, turnover, rejection reasons and the benchmarks, not return alone. A rejected
  signal records a capital constraint, not a failure.
- Research projections: `result_query` `portfolio_summary`, `portfolio_equity`, `portfolio_allocations`,
  `portfolio_contributions`, `portfolio_rebalances`, `regime_timeline`, `regime_summary`.
- An independent-model plan is accepted by `create` and its job then fails (`the portfolio runner
  requires SHARED_PORTFOLIO capital mode on the frozen plan`). Confirm with `job_control`.
- The classifier's full parameters are part of identity; a matching `revision` string alone is not the
  same classification. Do not change a regime gate the user froze.
- This is a simulation. Do not report summed independent-model results as a shared portfolio return.

## Errors

- `INVALID_CONFIG: classifier requires sma_long >= sma_short >= sma_mid`
- `INVALID_CONFIG: max_gross_exposure plus min_cash_weight must not exceed one`
- `INPUT_HASH_MISMATCH: submitted plan digest mismatch`: copy the plan's `input_digest`.
- `INVALID_CONFIG: portfolio fact page must be in 1..=500`

Schema: [`schema/tools/portfolio_backtest.json`](schema/tools/portfolio_backtest.json),
or `backcraft tool-schema portfolio_backtest --action create`.
