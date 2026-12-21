# plan_backtest

Resolve datasets, policy revisions and assumptions of an `ExperimentSpec` and freeze them into an
immutable plan. The reply's `id` (plan id) and `input_digest` are the inputs of `run_backtests` or, for
`SHARED_PORTFOLIO` plans, `portfolio_backtest`.

Side effect: write. Stores a plan.

## Request

`{"request_id": "...", "spec": <ExperimentSpec>}`; no action.

| `spec` field | Content |
|---|---|
| `schema_version` | `"3.0"` for new experiments; v1/v2 reproductions keep their contract |
| `dataset_ids` | datasets, including other markets and intervals a policy reads |
| `markets` | e.g. `["KRW-ETH"]` |
| `range` | `{start, end}` UTC, `[start, end)` |
| `strategies` | `[]` in v3 |
| `policy_selections` | exact policy references |
| `causal_execution` | `"DECLARED_POLICY_WARMUP"` for v3 policy warm-up |
| `decision_interval`, `execution_resolution` | `m1`, `m5`, `m15`, `h1`, `h4`, `d1` |
| `latency_ms` | integer; 0 for shared capital |
| `initial_cash` | decimal string |
| `costs` | `buy_fee_bps`, `sell_fee_bps`, `maker_fee_bps`, `half_spread_bps`, `slippage_bps`, `impact_bps` (strings), `assumption_label`, optional `dynamic` |
| `execution` | `{"kind":"NEXT_BAR_OPEN","participation_cap":"0.01"}`, `PASSIVE_BUY`, `PASSIVE_LIMIT` |
| `market_rules` | `id`, `provenance` (`EXPLICIT_SCENARIO`/`VERIFIED_HISTORICAL`), `valid_range`, `observed_at`, `source_refs`, `assumption_label`, `min_notional`, `quantity_step`, `ticks`; optional `market_rules_history` |
| `terminal_policy` | `MARK_TO_MARKET` or `LIQUIDATE_SCENARIO` |
| `pit_policy` | `"STRICT_PIT"` |
| `evidence_snapshot_id`, `evidence_unavailable` | `null`, `"CASH_WITH_MATCHED_CONTROL"` |
| `report_clock` | `{"timezone":"UTC","min_annualization_days":1,"risk_free_annual":0.0}` |
| `seed` | integer |
| `capital_mode` | optional: `INDEPENDENT_MODELS` (default) or `SHARED_PORTFOLIO` |
| `protection` | optional: `hard_stop_loss_bps`, `take_profit_bps`, `trailing_stop_bps` (integers), `intrabar_path` (`PESSIMISTIC_FIRST`/`ADAPTIVE_OPEN_PROXIMITY`) |

Server limits: 100,000 events per model, 400,000 per run. Check size first with
[`preflight_backtest`](preflight_backtest.md).

## Example

```json
{
  "request_id": "plan-eth-h1-001",
  "spec": {
    "schema_version": "3.0",
    "dataset_ids": [
      "dataset-c5c05e32848eba1bb3246578acb30f267b166c99e15dc3e3fff5251282078263"
    ],
    "markets": [
      "KRW-ETH"
    ],
    "range": {
      "start": "2026-11-24T00:00:00Z",
      "end": "2026-12-08T00:00:00Z"
    },
    "strategies": [],
    "policy_selections": [
      {
        "policy_id": "policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9",
        "revision_id": "policy-revision-ea55192a516662ef2aecf34ceb14ee0d4f395d1f9666f69ec14d6394264fcc17",
        "definition_digest": "ab88deaf26baf2916d18aadaa2ab4e513faa2f54f1fe8c13aabf6a22a6aeee59"
      },
      {
        "policy_id": "policy-350dc162a61670696c257558eaf824ed38a41ee114a0057db729aba01408c5b3",
        "revision_id": "policy-revision-caa50e3659ae2acaf788c968e888e46774e7993f1b8f796602bf77bee915bc18",
        "definition_digest": "a2262deb9c6001af7c20326c36a443bdb7c91df9c2bca3ed89f19716c012c599"
      }
    ],
    "causal_execution": "DECLARED_POLICY_WARMUP",
    "decision_interval": "h1",
    "execution_resolution": "h1",
    "latency_ms": 0,
    "initial_cash": "10000000",
    "costs": {
      "buy_fee_bps": "5",
      "sell_fee_bps": "5",
      "maker_fee_bps": "5",
      "half_spread_bps": "0",
      "slippage_bps": "2",
      "impact_bps": "0",
      "assumption_label": "Example scenario: 5bp fees, 2bp slippage"
    },
    "execution": {
      "kind": "NEXT_BAR_OPEN",
      "participation_cap": "0.01"
    },
    "market_rules": {
      "id": "example-explicit-rules",
      "provenance": "EXPLICIT_SCENARIO",
      "valid_range": {
        "start": "2026-11-24T00:00:00Z",
        "end": "2026-12-08T00:00:00Z"
      },
      "observed_at": "2026-12-08T00:00:00Z",
      "source_refs": [
        "https://docs.upbit.com/kr/docs/krw-market-info"
      ],
      "assumption_label": "Example scenario: 5000 KRW minimum order, single tick size",
      "min_notional": "5000",
      "quantity_step": "0.00000001",
      "ticks": [
        {
          "lower_bound": "0",
          "tick": "0.00000001"
        }
      ]
    },
    "terminal_policy": "MARK_TO_MARKET",
    "evidence_snapshot_id": null,
    "pit_policy": "STRICT_PIT",
    "evidence_unavailable": "CASH_WITH_MATCHED_CONTROL",
    "report_clock": {
      "timezone": "UTC",
      "min_annualization_days": 1,
      "risk_free_annual": 0.0
    },
    "seed": 20261209
  }
}
```

Reply (abridged). The second policy reads KRW-BTC `h4`; the dataset holds KRW-BTC and KRW-ETH `h1` with warm-up, and `h4` is aggregated from `h1`:

```text
{"id":"plan-0e11c9ee…","input_digest":"41b6a072…",
 "admissions":[{"market":"KRW-ETH","model_id":"model-c3d8…","policy_ref":{...},"reasons":[],"status":"ELIGIBLE",...}],
 "estimated_events":8736,
 "warnings":["HISTORICAL_REPLAY / BAR_CLOSE_ASSUMED; all fills are SIMULATED_ONLY",
             "independent cash account for each asset-strategy; not a shared-capital portfolio",
             "UNVERIFIED_HISTORICAL_RULES: explicit rule scenario, not verified historical rules"]}
```

Then run it and poll the job:

```sh
echo '{"request_id":"run-eth-h1-001","plan_id":"plan-0e11…","input_digest":"41b6…"}' | backcraft call run_backtests --request -
echo '{"action":"get","job_id":"job-c213…"}' | backcraft call job_control --request -
```

## Blocked models

A plan with insufficient data is still stored (exit 0) and marks the model `BLOCKED_DATA` with a
reason in `admissions[].reasons`:

- `BLOCKED_DATA[DATA_GAP]`: the range runs past the dataset end, or only coarser data exists, or a
  recorded no-trade hole lies inside the execution window (the range plus one prior execution bar).
- `BLOCKED_DATA[INSUFFICIENT_WARMUP]`: another market's source window starts after the declared warm-up.
- `BLOCKED_DATA[INTERVAL_NOT_STORED]`: no dataset stores bars of the decision or execution interval.
  Decision and execution bars must be stored observations; only indicator sources (`interval=` in the
  DSL) are resampled.

Collect more data or agree a new range with the user. Do not drop blocked models silently, interpolate,
or shorten the period without saying so. Upbit emits no candle for a minute without trades. A recorded
hole outside the execution window does not block; one inside does, from one quiet minute to a
multi-hour maintenance span. Move the range or split the study around it, and say which spans you
avoided. These plan-time blocks apply to independent-model plans only. A `SHARED_PORTFOLIO` plan is
admitted across a hole and fails later inside the portfolio run, so check its window yourself.

A plan stored before these blocks existed keeps its `ELIGIBLE` admission and fails at run time.
Planning the same spec again is `CONFLICT` (the plan id derives from the spec); change the range or the
datasets instead.

## Errors

- `INVALID_CONFIG: unknown dataset …`: find it with `dataset_query` `list`.
- `CONFLICT: plan or request identity already has different content`: a different spec under a used
  `request_id`; use a new one.
- `INPUT_HASH_MISMATCH` at `run_backtests`/`portfolio_backtest`: copy `input_digest` verbatim.
- A `SHARED_PORTFOLIO` plan sent to `run_backtests` is accepted, then the job fails: `SHARED_PORTFOLIO
  plans execute through the portfolio runner, not per-model backtests`.

## Rules

- All fills are `SIMULATED_ONLY`. `EXPLICIT_SCENARIO` market rules are not verified history; say so
  before interpreting results.
- Splitting a period into several plans restarts each run's cash and policy state.

Schema: [`schema/tools/plan_backtest.json`](schema/tools/plan_backtest.json).
