# research_suite

Batch and walk-forward studies over several policy revisions (candidates) under one template and cost
scenarios. Walk-forward picks a winner per fold on the selection window and runs only that winner on the
evaluation window.

Side effect: write (`create`, `pause`, `resume`); `plan` is a read-only admission preview; `get`,
`list`, `cases`, `comparisons` read.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `plan` | `request` | size and limit verdict; creates nothing |
| `create` | `request` | create the suite and start it; the same `request_id` returns the same suite |
| `get` | `suite_id` | `status`, `completed_runs`/`planned_runs`, `selected_folds` (winner, eliminated candidates), `winner_consistency_ratio` |
| `list` | `limit`, `cursor` | suites |
| `cases` | `suite_id`, `limit`, `cursor` | runs: `phase`, `fold_index`, `scenario_index`, `plan_id`, `run_id`, `job_id`, `status` |
| `comparisons` | `suite_id`, `limit`, `cursor` | per fold, scenario and candidate: `net_pnl`, `max_drawdown`, `turnover`, `cumulative_fees` |
| `pause`, `resume` | `suite_id` | running suites only; a paused suite stays paused across restarts and does not rerun completed cases |

`request` is `{request_id, template, design, cost_sweep}`:

- `template`: a v3 `ExperimentSpec` (`schema_version:"3.0"`, `strategies:[]`, the candidates in
  `policy_selections`, `pit_policy:"STRICT_PIT"`, `causal_execution:"DECLARED_POLICY_WARMUP"`). See
  [`plan_backtest`](plan_backtest.md). `policy_write` `sweep` returns a ready candidate list.
- `design`: `{"kind":"batch"}` or
  `{"kind":"walk_forward","selection_bars":N,"evaluation_bars":N,"step_bars":N,"embargo_bars":N}`, in
  decision-interval bars.
- `cost_sweep`: `{"fee_bps":["5","10"],"slippage_bps":["2"]}`. Scenarios are the product of both
  lists; each replaces the template's buy, sell and maker fee and slippage. A template with
  `costs.dynamic` cannot be swept.
- Limits: 64 runs, 256 comparison cells, 12 folds, 4 scenarios, 8 active suites, page `limit` 1..100.

## Example

```json
{"action": "get", "suite_id": "suite-1c0866f9e9ba4cd9061fe0a0a04566b1c5cbd3028aaf1db713b338aa70892a74"}
```

A walk-forward `plan` is `{"action":"plan","request":{"request_id":"…","template":<spec>,
"design":{"kind":"walk_forward","selection_bars":96,"evaluation_bars":48,"step_bars":144,"embargo_bars":0},
"cost_sweep":{"fee_bps":["5","10"],"slippage_bps":["2"]}}}`. Its reply:

```text
{"admission":{"result":"admitted"},"candidates":2,"markets":1,"folds":2,"cost_scenarios":2,
 "planned_runs":8,"comparison_cells":12,"estimated_model_events":4368,"estimated_run_events":12480,
 "estimated_storage_bytes":4992000,"suggestions":[],
 "notes":["planner is read-only; create additionally checks policy revisions exist and stay unchanged"]}
```

If running was requested too, send the same `request` with `"action":"create"` and poll `get`.

## Notes

- A rejected `plan` still exits 0: `{"admission":{"result":"rejected","violations":[{"item":"suite_runs",
  "requested":260,"allowed":64},…]},"suggestions":[…]}`. Relay the numbers and every suggestion,
  warnings included. Splitting by market keeps selection meaning; splitting candidates or reducing
  scenarios changes the selection aggregates.
- Read every page of `cases`/`comparisons` (follow `next_cursor`); do not extrapolate from one page.
- Per-run detail: `result_query` `summary` and `diagnostic_digest` (pass the cumulative `trial_count`
  when several candidates were tried, then read `dsr` and `overfit_risk`).
- A fold's winner is fixed once selected. Changing folds or candidates because a result is unwelcome
  changes the research; do it only as a new request on the user's instruction.

## Errors

- `RESOURCE_LIMIT: suite scenario count 5 exceeds 4`: check with `plan` first.
- `CONFLICT: completed suite cannot pause`
- `INVALID_CONFIG: unknown research suite`: find it with `list`.
- `INVALID_CONFIG: research page limit must be in 1..=100`

Schema: [`schema/tools/research_suite.json`](schema/tools/research_suite.json),
or `backcraft tool-schema research_suite --action plan`.
