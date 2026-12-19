# `preflight_backtest` — CLI usage

`preflight_backtest` compares the expected event size of one `ExperimentSpec` against server limits. It is a pure
calculation that reads or writes no datasets, policies, plans or jobs (read-only). So it does not check whether the
dataset or policy references actually exist. Use it to gauge size before planning; if it passes, submit the same `spec`
to `plan_backtest` (`cli-plan_backtest.md`).

Not in the public MCP list. Run with `backcraft call preflight_backtest --request <file | ->`.
An offline command doing the same calculation also exists: `backcraft preflight --request <spec.json>`. It
does not open the data root, so it can be used even while a server is running.

## Request shape

The request body is the `ExperimentSpec` itself (no `request_id`/`spec` wrapper, no action). For the field list and a
complete example, use the `spec` part of `cli-plan_backtest.md` as is.

## Example

Save only the `spec` object of the `cli-plan_backtest.md` example as `spec.json`.

```sh
backcraft call preflight_backtest --request spec.json --pretty
```

Actual response:

```json
{
  "active_limits": {"collection_evaluation_days": 366, "collection_evaluation_seconds": 31622400,
                    "collection_rows": 200000, "model_events": 100000, "run_events": 400000},
  "exceeded_limits": [],
  "request_size": {"collection_rows": null, "evaluation_days": 14, "evaluation_seconds": 1209600,
                   "max_model_events": 4368, "model_count": 2, "run_events": 8736},
  "segment_mode_guidance": "Independent windows reset capital and policy state. Continuous segments carry both across boundaries. Internal segmentation does not raise the limits of a single run.",
  "within_limits": true
}
```

Next step: if `within_limits:true`, go to `plan_backtest`.

Response fields:

| Field | Meaning |
|---|---|
| `request_size.model_count` | number of markets × number of policy selections |
| `request_size.max_model_events` | max events of one model (limit `model_events`) |
| `request_size.run_events` | events of the whole run (limit `run_events`) |
| `request_size.evaluation_days`/`evaluation_seconds` | evaluation range length |
| `request_size.collection_rows` | value only for collection requests; `null` for backtest specs |
| `exceeded_limits[]` | `item`, `requested`, `allowed`, `excess`, `reduction_conditions` |

Widening `markets` to `["KRW-BTC","KRW-ETH"]` in the same spec actually gave `model_count` 4, `run_events` 17,472
(adding `capital_mode:"SHARED_PORTFOLIO"` leaves this calculation the same).

## Same calculation without a server

```sh
backcraft preflight --request spec.json
```

It does not open the data root, so it works with no server and also while a server owns the root. The actual output
printed the same values as the example above as indented JSON, with exit code 0. Per its help, this command has no `--data-root` argument.

## When limits are exceeded

Changing the same `spec` to `m1`/`m1`, 2026-01-01~2026-12-01 (and widening `market_rules.valid_range` to cover that range; otherwise it fails with `UNVERIFIED_MARKET_RULES: rules do not cover evaluation range`) returns the following with exit code 0 (summary):

```json
{"within_limits": false,
 "exceeded_limits": [
   {"item": "MODEL_EVENTS", "requested": 6252480, "allowed": 100000, "excess": 6152480,
    "reduction_conditions": ["shorten the evaluation range", "use coarser decision or execution intervals"]},
   {"item": "RUN_EVENTS", "requested": 12504960, "allowed": 400000, "excess": 12104960,
    "reduction_conditions": ["reduce markets or policy/strategy selections", "shorten the evaluation range", "use coarser decision or execution intervals"]}],
 "request_size": {"evaluation_days": 334, "model_count": 2, "max_model_events": 6252480, "run_events": 12504960}}
```

Show `requested`/`allowed`/`excess` and `reduction_conditions` to the user as is; decide between period splitting,
interval change or market reduction per user instruction or already agreed scope. Also relay that splitting the period
into independent runs restarts each run's cash and policy state (`segment_mode_guidance`).

If the event limit is exceeded at the plan or execution stage, the error body's `hint.minimal_fix_hint` ends with the
following sentence (text from the source; this path was not reproduced directly while writing this document):
`validate sizing with \`preflight_backtest\` (\`backcraft call preflight_backtest\` on the server's machine or from the desktop app) before submitting.`
It means even MCP-only agents should run this tool via the CLI.

## Common errors

- Sending the `{"request_id":..., "spec":...}` wrapper as is gets rejected before execution:
  `{"tool":"preflight_backtest","error":"unknown field \`request_id\`, expected one of \`schema_version\`, \`dataset_ids\`, ...","hint":{"error_code":"CONTRACT_PARSE","offending_field":"request_id",...}}`.
  Send only the `spec` content.
- A missing field or typo yields the field name in the same `-32602` format.
  Start from the example `spec` in `cli-plan_backtest.md`.

## When you need more schema

`backcraft tool-schema preflight_backtest` (14,900 bytes). This tool has no action.
