# `plan_backtest` — CLI usage

`plan_backtest` takes an `ExperimentSpec` (experiment specification), resolves datasets, policy revisions and assumptions, and freezes
them into an immutable plan (writes: stores a plan row). The response's `id` (plan ID) and `input_digest` are the execution
inputs. Run independent-model plans with `run_backtests`, also on MCP, and check the
terminal state with `job_control` (`get`). Run `capital_mode:"SHARED_PORTFOLIO"` plans with `portfolio_backtest`
(backcraft-research `references/cli-portfolio_backtest.md`). To see size first, use
`preflight_backtest` (`cli-preflight_backtest.md`).

Prerequisites: a `dataset_id` from the terminal output of MCP `dataset_query` or `collect_data`, and
a policy reference `{policy_id, revision_id, definition_digest}` from `policy_write`/`policy_query`.

Not in the public MCP list. Run with `spot-lab call plan_backtest --request <file | ->`.

## Request shape

`{"request_id": "...", "spec": <ExperimentSpec>}`. There is no action field.

| Field (`spec`) | Content | Note |
|---|---|---|
| `schema_version` | `"3.0"` for new experiments | v1/v2 reproductions keep the original contract |
| `dataset_ids` | list of dataset IDs to use | also include the reference market and interval of external `source_market` |
| `markets` | e.g. `["KRW-ETH"]` | |
| `range` | `{start, end}` UTC, `[start, end)` | |
| `strategies` | `[]` in v3 | |
| `policy_selections` | array of policy references | all three values exact |
| `causal_execution` | `"DECLARED_POLICY_WARMUP"` | when using v3 policy warmup |
| `decision_interval`, `execution_resolution` | `m1/m5/m15/h1/h4/d1` | |
| `latency_ms` | integer | only 0 for shared capital |
| `initial_cash` | decimal string | |
| `costs` | `buy_fee_bps`, `sell_fee_bps`, `maker_fee_bps`, `half_spread_bps`, `slippage_bps`, `impact_bps` (strings), `assumption_label` | optional `dynamic` |
| `execution` | `{"kind":"NEXT_BAR_OPEN","participation_cap":"0.01"}` etc. | `PASSIVE_BUY`, `PASSIVE_LIMIT` |
| `market_rules` | `id`, `provenance` (`EXPLICIT_SCENARIO`/`VERIFIED_HISTORICAL`), `valid_range`, `observed_at`, `source_refs`, `assumption_label`, `min_notional`, `quantity_step`, `ticks` | optional `market_rules_history` |
| `terminal_policy` | `MARK_TO_MARKET` or `LIQUIDATE_SCENARIO` | |
| `pit_policy` | `"STRICT_PIT"` | |
| `evidence_snapshot_id`, `evidence_unavailable` | `null`, `"CASH_WITH_MATCHED_CONTROL"` | |
| `report_clock` | `{"timezone":"UTC","min_annualization_days":1,"risk_free_annual":0.0}` | |
| `seed` | integer | |
| `capital_mode` (optional) | `INDEPENDENT_MODELS` (default) or `SHARED_PORTFOLIO` | |
| `protection` (optional) | `hard_stop_loss_bps`, `take_profit_bps`, `trailing_stop_bps` (integers), `intrabar_path` (`PESSIMISTIC_FIRST`/`ADAPTIVE_OPEN_PROXIMITY`) | |

- Amounts, fees and weights are decimal strings. Times are UTC RFC 3339 (`Z`).
- Same `request_id` with different content is `CONFLICT`. If the content changes, use a new `request_id`.
- Server limits (`active_limits`): model events 100,000, run events 400,000, collection evaluation 366 days.

## Example — freeze an independent-model plan → execute

`plan.json`:

```json
{
  "request_id": "skill-plan-eth-h1-001",
  "spec": {
    "schema_version": "3.0",
    "dataset_ids": ["dataset-c5c05e32848eba1bb3246578acb30f267b166c99e15dc3e3fff5251282078263"],
    "markets": ["KRW-ETH"],
    "range": {"start": "2026-11-24T00:00:00Z", "end": "2026-12-08T00:00:00Z"},
    "strategies": [],
    "policy_selections": [
      {"policy_id": "policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9",
       "revision_id": "policy-revision-ea55192a516662ef2aecf34ceb14ee0d4f395d1f9666f69ec14d6394264fcc17",
       "definition_digest": "ab88deaf26baf2916d18aadaa2ab4e513faa2f54f1fe8c13aabf6a22a6aeee59"},
      {"policy_id": "policy-350dc162a61670696c257558eaf824ed38a41ee114a0057db729aba01408c5b3",
       "revision_id": "policy-revision-caa50e3659ae2acaf788c968e888e46774e7993f1b8f796602bf77bee915bc18",
       "definition_digest": "a2262deb9c6001af7c20326c36a443bdb7c91df9c2bca3ed89f19716c012c599"}
    ],
    "causal_execution": "DECLARED_POLICY_WARMUP",
    "decision_interval": "h1",
    "execution_resolution": "h1",
    "latency_ms": 0,
    "initial_cash": "10000000",
    "costs": {
      "buy_fee_bps": "5", "sell_fee_bps": "5", "maker_fee_bps": "5",
      "half_spread_bps": "0", "slippage_bps": "2", "impact_bps": "0",
      "assumption_label": "Example scenario: assumes 5bp fees, 2bp slippage"
    },
    "execution": {"kind": "NEXT_BAR_OPEN", "participation_cap": "0.01"},
    "market_rules": {
      "id": "skill-example-explicit-rules",
      "provenance": "EXPLICIT_SCENARIO",
      "valid_range": {"start": "2026-11-24T00:00:00Z", "end": "2026-12-08T00:00:00Z"},
      "observed_at": "2026-12-08T00:00:00Z",
      "source_refs": ["https://docs.upbit.com/kr/docs/krw-market-info"],
      "assumption_label": "Example scenario: assumes 5000 KRW minimum order, single tick size",
      "min_notional": "5000",
      "quantity_step": "0.00000001",
      "ticks": [{"lower_bound": "0", "tick": "0.00000001"}]
    },
    "terminal_policy": "MARK_TO_MARKET",
    "evidence_snapshot_id": null,
    "pit_policy": "STRICT_PIT",
    "evidence_unavailable": "CASH_WITH_MATCHED_CONTROL",
    "report_clock": {"timezone": "UTC", "min_annualization_days": 1, "risk_free_annual": 0.0},
    "seed": 20261209
  }
}
```

The second policy references KRW-BTC h4 indicators. The dataset holds both KRW-BTC and KRW-ETH h1 (200-bar warmup),
so h4 is aggregated from h1.

```sh
spot-lab call plan_backtest --request plan.json > plan-out.json
```

Response (summary, `spec`·`policy_revisions` omitted):

```json
{"id":"plan-0e11c9eee9232d15423f2b0379fd96a989c0f43da32679ec125b080aee6b5b5f",
 "input_digest":"41b6a0722c23a200ea65b7906907a37495e1a6cb8c23a083907fc0c5c33dfca7",
 "admissions":[{"market":"KRW-ETH","model_id":"model-c3d8…","policy_ref":{...},"reasons":[],"status":"ELIGIBLE","strategy":"OTHER"},
               {"market":"KRW-ETH","model_id":"model-b9a7…","policy_ref":{...},"reasons":[],"status":"ELIGIBLE","strategy":"OTHER"}],
 "estimated_events":8736,
 "request_size":{"evaluation_days":14,"max_model_events":4368,"model_count":2,"run_events":8736,"collection_rows":null,"evaluation_seconds":1209600},
 "warnings":["HISTORICAL_REPLAY / BAR_CLOSE_ASSUMED; all fills are SIMULATED_ONLY",
             "independent cash account for each asset-strategy; not a shared-capital portfolio",
             "UNVERIFIED_HISTORICAL_RULES: explicit rule scenario, not verified historical rules"]}
```

Next step: check that every `admissions[].status` is `ELIGIBLE` and relay `warnings` to the user.
Then execute via MCP or CLI:

```sh
echo '{"request_id":"skill-run-eth-h1-001","plan_id":"plan-0e11c9eee9232d15423f2b0379fd96a989c0f43da32679ec125b080aee6b5b5f","input_digest":"41b6a0722c23a200ea65b7906907a37495e1a6cb8c23a083907fc0c5c33dfca7"}' \
  | spot-lab call run_backtests --request -
echo '{"action":"get","job_id":"job-c2130267a4f4925505e86fe10bf59aaa92a7ddae67673a85e253639e19a67915"}' \
  | spot-lab call job_control --request -
```

Actual terminal state: `{"state":"COMPLETED","output":{"kind":"RUN","run_id":"run-607d156c…","completed_models":2,"blocked_models":0}}`.
For result queries go to the backcraft-results skill.

## When the plan succeeds but cannot execute

Even with insufficient data, `plan_backtest` stores the plan with exit code 0 and marks the affected model
`"status":"BLOCKED_DATA"`. Actual response examples:

- Range extends past the dataset end: `"BLOCKED_DATA[DATA_GAP]: market=KRW-ETH interval=H1 window=[2026-11-29T17:00:00Z..2026-12-12T00:00:00Z) - H1 source window for KRW-ETH is incomplete, duplicated or misaligned"`
- Only data coarser than the decision interval: `"BLOCKED_DATA[DATA_GAP]: ... interval=M1 ... - no native M1 or divisible finer observations for KRW-ETH"`
- Insufficient external-market warmup: `"BLOCKED_DATA[INSUFFICIENT_WARMUP]: market=KRW-BTC interval=H4 ... - source window starts after the declared warmup boundary"`

Read `admissions[].reasons` and collect more data or re-agree the range with the user. Do not drop blocked models
arbitrarily. Do not interpolate prices or silently shorten the period.

## Common errors

- `INVALID_CONFIG: unknown dataset dataset-0000…`: no such `dataset_id`. Find it again with `dataset_query` (`list`).
- `CONFLICT: plan or request identity already has different content`: you sent a different `spec` under the same
  `request_id`. Use a new `request_id`. This error's `minimal_fix_hint` mentions `policy_query` and
  `expected_parent_revision_id`, but they do not apply to plans. Only a new `request_id` is needed.
- `INPUT_HASH_MISMATCH` (`run_backtests`/`portfolio_backtest`): `input_digest` differs from the plan.
  Copy the value from the `plan_backtest` response verbatim.
- Sending a `SHARED_PORTFOLIO` plan to `run_backtests` submits successfully, but the job ends `FAILED`
  (`INVALID_CONFIG: SHARED_PORTFOLIO plans execute through the portfolio runner, not per-model backtests`).
- If the request is too large, check `exceeded_limits` with `preflight_backtest` before planning.

## When you need more schema

`spot-lab tool-schema plan_backtest` (13,887 bytes). The tool has no action, so do not use `--action`.

## Safety rules

- All fills are `SIMULATED_ONLY`, not real orders.
- `EXPLICIT_SCENARIO` market rules are not verified historical rules. State this before interpreting results.
- Splitting a period into several independent plans restarts each run's cash and policy state.
