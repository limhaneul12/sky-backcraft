# `research_suite` — CLI usage

`research_suite` groups several policy revisions (candidates) under one template and cost scenarios, plans a batch or
walk-forward study (`plan`, stores nothing) and runs it (`create`, write: creates a persistent suite and its plans and
runs). Walk-forward picks a winner per fold on the selection window and runs only that winner on the evaluation
window. Read progress and results with `get`/`cases`/`comparisons`; stop or continue with `pause`/`resume`.

Prerequisites: candidate policy references (`revisions[].reference` from `policy_write` `sweep`, or the `create`/`revise`
response) and dataset IDs. The template has the same format as `plan_backtest`'s `ExperimentSpec` (backcraft-experiment's
`references/cli-plan_backtest.md`). Continue with result runs through MCP `result_query`/`export_report`.

Not in the public MCP list. Run with `backcraft call research_suite --request <file | ->`.

## Action summary

| action | Required fields | Content |
|---|---|---|
| `plan` | `request` | Size/limit verdict. Creates nothing |
| `create` | `request` | Creates the suite and starts running. Same `request_id` = same suite |
| `get` | `suite_id` | Summary: `status`, `completed_runs`/`planned_runs`, `total_candidates`, `assumptions_provenance`, `selected_folds` (`eligible_candidates`, `eliminated_candidates[]`), `winner_consistency_ratio` |
| `list` | `offset`, `limit` | Suite list |
| `cases` | `suite_id`, `offset`, `limit` | Individual runs (cases): `phase`, `fold_index`, `scenario_index`, `plan_id`, `run_id`, `status` |
| `comparisons` | `suite_id`, `offset`, `limit` | Per fold, scenario and candidate: `net_pnl`, `max_drawdown`, `turnover`, `cumulative_fees` |
| `pause` / `resume` | `suite_id` | In-progress suites only |

`request` = `{request_id, template, design, cost_sweep}`.

- `template`: accepts only a v3 `ExperimentSpec` (`schema_version:"3.0"`, `strategies:[]`,
  `policy_selections:[candidates]`, `pit_policy:"STRICT_PIT"`, `causal_execution:"DECLARED_POLICY_WARMUP"`).
- `design`: `{"kind":"batch"}` or `{"kind":"walk_forward","selection_bars":N,"evaluation_bars":N,"step_bars":N,"embargo_bars":N}`
  (unit: decision-interval bars).
- `cost_sweep`: `{"fee_bps":["5","10"],"slippage_bps":["2"]}`. Scenario count = product of the two array lengths.
  Each scenario replaces the template `costs` buy, sell and maker fees and slippage.
- Limits (`contracts/research.rs`): runs 64, comparison cells 256, folds 12, scenarios 4, active suites 8,
  page `limit` 1~100. A template with `costs.dynamic` cannot be used with a cost sweep.

## Example 1. `plan` (walk-forward)

Put the whole `spec` from the `cli-plan_backtest.md` example into `template` as is (elided here).

```json
{
  "action": "plan",
  "request": {
    "request_id": "skill-suite-walk-001",
    "template": { "...": "full spec from cli-plan_backtest.md" },
    "design": {"kind": "walk_forward", "selection_bars": 96, "evaluation_bars": 48, "step_bars": 144, "embargo_bars": 0},
    "cost_sweep": {"fee_bps": ["5", "10"], "slippage_bps": ["2"]}
  }
}
```

```sh
backcraft call research_suite --request suite-plan.json --pretty
```

Actual response:

```json
{"admission":{"result":"admitted"},"candidates":2,"markets":1,"folds":2,"cost_scenarios":2,
 "planned_runs":8,"comparison_cells":12,"estimated_model_events":4368,"estimated_run_events":12480,
 "estimated_storage_bytes":4992000,"suggestions":[],
 "notes":["planner is read-only; create additionally checks policy revisions exist and stay unchanged"]}
```

Next: if only a plan was requested, report here. If running was also requested, send the same
`request` with `"action":"create"`.

## Example 2. `create` → `get`

```sh
sed 's/"action": "plan"/"action": "create"/' suite-plan.json > suite-create.json
backcraft call research_suite --request suite-create.json
```

The response has `id` (`suite-1c0866f9e9ba4cd9061fe0a0a04566b1c5cbd3028aaf1db713b338aa70892a74`),
`input_digest`, `candidate_refs`, `cost_scenarios` (each `assumption_label` gets `research_suite fee_bps=5 slippage_bps=2; …`
prefixed), `completed_runs:0`, `planned_runs:8`. Sending the same `request` again returns the same `id`.

Check progress by calling `get` every few seconds:

```sh
echo '{"action":"get","suite_id":"suite-1c0866f9e9ba4cd9061fe0a0a04566b1c5cbd3028aaf1db713b338aa70892a74"}' \
  | backcraft call research_suite --request -
```

Completed response (abridged):

```json
{"status":"completed","completed_runs":8,"planned_runs":8,"blocked_or_failed_runs":0,"failure":null,
 "winner_consistency_ratio":1.0,
 "selected_folds":[{"index":0,"selection_range":{"start":"2026-11-24T00:00:00Z","end":"2026-11-28T00:00:00Z"},
                    "evaluation_range":{"start":"2026-11-28T00:00:00Z","end":"2026-11-30T00:00:00Z"},
                    "winner":{"policy_id":"policy-350dc162…","revision_id":"policy-revision-b2ec492c…","definition_digest":"f1d8e309…"},
                    "unavailable_candidates":[]}, {"index":1, "...": "..."}]}
```

## Example 3. `cases` and `comparisons`

```sh
echo '{"action":"comparisons","suite_id":"suite-1c0866f9e9ba4cd9061fe0a0a04566b1c5cbd3028aaf1db713b338aa70892a74","offset":0,"limit":1}' \
  | backcraft call research_suite --request -
```

Actual response (abridged): `"returned_count":1,"total_count":12,"next_cursor":1`, `items[0]`:
`{"phase":"selection","fold_index":0,"scenario_index":0,"range":{...},"costs":{...},"comparison":{"market":"KRW-ETH","run_id":"run-32b6509e…","policy_ref":{...},"status":"COMPLETED","initial_equity":"10000000","final_equity":"10019640.07004045454900000000","net_pnl":"19640.07004045454900000000","cumulative_fees":"4997.50124264345100000000","net_return":{"value":0.0019640070040454205,"null_reason":null},"max_drawdown":{"value":0.009259259246871454,"null_reason":null},"turnover":{"value":0.9991940552490611,"null_reason":null},"closed_episodes":0,"semantic_digest":"…","causal_input_digest":"…"}}`

`cases` (`limit` 2) gives `items[]` with `id` (`suite-case-…`), `phase`, `fold_index`, `scenario_index`,
`plan_id`, `run_id`, `job_id`, `status` and returns `next_cursor` 2. Send it back as `cursor` and keep reading until
`next_cursor` is `null`. Do not extrapolate the whole set from one page.

Next: read per-run detail through MCP `result_query` (`summary`, `diagnostic_digest`). If several candidates
were tried, pass the cumulative trial count (`trial_count`) to `diagnostic_digest` and check `dsr`/`overfit_risk`.

## Example 4. `pause` / `resume`

```sh
echo '{"action":"pause","suite_id":"suite-b8a6985fc59f3b8b9635a5bac857696b6f19c2d79198a96118e7016b834022d7"}' \
  | backcraft call research_suite --request -
```

On a just-created batch suite (4 scenarios) the actual response was `"status":"paused","completed_runs":0,"planned_runs":4`,
and a `resume` of the same form returned `"status":"running"`. The repository's E2E check confirms that a paused suite stays
paused across a server restart and that resuming does not re-run completed cases.

## When the plan is rejected

`plan` returns a rejection with exit code 0 too. Actual response with 5 scenarios and short folds (abridged):

```json
{"admission":{"result":"rejected","violations":[
   {"item":"suite_scenarios","requested":5,"allowed":4},
   {"item":"suite_folds","requested":26,"allowed":12},
   {"item":"suite_runs","requested":260,"allowed":64},
   {"item":"suite_cells","requested":390,"allowed":256}]},
 "suggestions":["reduce the cost sweep to fee_bps x slippage_bps <= 4 scenarios",
   "warning: splitting cost scenarios changes per-candidate selection aggregates",
   "increase step_bars so fewer folds cover the evaluation range",
   "warning: changing folds changes the out-of-sample partition; keep fold windows fixed once selected", "..."]}
```

Relay the numbers and the `suggestions` warnings to the user verbatim. A market split preserves selection meaning, but
a candidate split or scenario reduction changes selection aggregates. Sending the same request as `create` is rejected with
`RESOURCE_LIMIT: suite scenario count 5 exceeds 4` (`code -32602`).

## Common errors

- `CONFLICT: completed suite cannot pause`: the suite already finished. Ignore the `policy_query` wording in the hint.
- `INVALID_CONFIG: unknown research suite`: no such `suite_id`. Find it with `list`.
- `INVALID_CONFIG: research page limit must be in 1..=100` (`code -32602`).
- `RESOURCE_LIMIT: suite scenario count 5 exceeds 4` (`code -32602`): check with `plan` first.

## When you need more schema

`backcraft tool-schema research_suite --action plan` (15,414 bytes; `create` 15,350). Read actions are
about 0.5 KB each; full schema 17,277 bytes.

## Safety rules

- Every run is a simulation on Upbit public data.
- Evaluation of a fold whose winner is fixed does not change the winner. Changing folds or candidates and re-running because
  the result is unwelcome changes research meaning, so record it as a new request only on user instruction.
