# result_query

Read bounded results of a finished run: the model ledger, summaries, costs, equity, diagnostics, and the
shared-portfolio allocation, attribution and regime projections.

Side effect: read.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `summary` | `run_id` | per-model result summary |
| `ledger` | `query` | one ledger section page: `query` is `{run_id, section, model_id?, range?, limit?, cursor?}`, `section` one of `signals`, `orders`, `order_events`, `fills`, `episodes`, `equity` |
| `costs` | `run_id`, `model_id` | fee and price-cost breakdown of one model |
| `equity_chart` | `run_id`, `model_id`, `max_points` | downsampled marks, `max_points` 4..4096; first and last are always kept |
| `diagnostic_digest` | `run_id` (+ `model_id`, `trial_count`) | diagnostics; pass the cumulative `trial_count` when several candidates were tried, then read `dsr` and `overfit_risk` |
| `portfolio_summary` | `run_id` | shared-portfolio summary with `execution_constraints` |
| `portfolio_equity`, `portfolio_allocations`, `portfolio_rebalances` | `run_id`, `limit`, `cursor` | portfolio series pages |
| `portfolio_contributions` | `run_id` | per-market attribution |
| `regime_timeline` | `run_id`, `limit`, `cursor` | regime classification over time |
| `regime_summary` | `run_id` | results per regime |

## Example

```json
{"action": "summary", "run_id": "run-607d156c80d9738b2d4cc80c252d33a63d6f904bbbda89c31231278d0efb41cf"}
```

## Notes

- Run ids come from the terminal job output (`job_control` `get`), `history_query` `runs`,
  `portfolio_backtest` `list` or `research_suite` `cases`.
- Every fill is simulated. Unknown values are `null` with a `null_reason`, never zero.
- Read every page before summarizing a whole ledger; send `next_cursor` back as `cursor`.
- For files, use [`export_report`](export_report.md) and [`artifact_query`](artifact_query.md).

Schema: [`schema/tools/result_query.json`](schema/tools/result_query.json),
or `backcraft tool-schema result_query --action <name>`.
