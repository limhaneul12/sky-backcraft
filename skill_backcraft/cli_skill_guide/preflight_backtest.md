# preflight_backtest

Estimate the event size of one `ExperimentSpec` against the server's limits. Pure computation: it reads
and writes no dataset, policy, plan or job, so it does not check that the referenced ids exist.

Side effect: read.

## Request

The body is the `ExperimentSpec` itself: no `request_id`, no `spec` wrapper, no action. The field list
is in [`plan_backtest`](plan_backtest.md).

## Example

```json
{
  "schema_version": "3.0",
  "dataset_ids": ["dataset-c5c05e32848eba1bb3246578acb30f267b166c99e15dc3e3fff5251282078263"],
  "markets": ["KRW-ETH"],
  "range": {"start": "2026-11-24T00:00:00Z", "end": "2026-12-08T00:00:00Z"},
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
    "assumption_label": "Example scenario: 5bp fees, 2bp slippage"
  },
  "execution": {"kind": "NEXT_BAR_OPEN", "participation_cap": "0.01"},
  "market_rules": {
    "id": "example-explicit-rules",
    "provenance": "EXPLICIT_SCENARIO",
    "valid_range": {"start": "2026-11-24T00:00:00Z", "end": "2026-12-08T00:00:00Z"},
    "observed_at": "2026-12-08T00:00:00Z",
    "source_refs": ["https://docs.upbit.com/kr/docs/krw-market-info"],
    "assumption_label": "Example scenario: 5000 KRW minimum order, single tick size",
    "min_notional": "5000",
    "quantity_step": "0.00000001",
    "ticks": [{"lower_bound": "0", "tick": "0.00000001"}]
  },
  "terminal_policy": "MARK_TO_MARKET",
  "report_clock": {"timezone": "UTC", "min_annualization_days": 1, "risk_free_annual": 0.0},
  "seed": 20261209
}
```

Reply:

```text
{"active_limits":{"collection_evaluation_days":366,"collection_rows":200000,"model_events":100000,"run_events":400000,...},
 "exceeded_limits":[],
 "request_size":{"collection_rows":null,"evaluation_days":14,"max_model_events":4368,"model_count":2,"run_events":8736,...},
 "segment_mode_guidance":"Independent windows reset capital and policy state. ...",
 "within_limits":true}
```

| Field | Meaning |
|---|---|
| `request_size.model_count` | markets × policy selections |
| `request_size.max_model_events` | largest single model (limit `model_events`, configurable `100,000..=1,000,000` in Desktop Settings / `--max-model-events`) |
| `request_size.run_events` | whole run (limit `run_events`, configurable `400,000..=1,000,000` in Desktop Settings / `--max-run-events`, `>= model_events`) |
| `request_size.collection_rows` | `null` for a backtest spec |
| `exceeded_limits[]` | `item`, `requested`, `allowed`, `excess`, `reduction_conditions` |

## Notes

- `within_limits:true` → send the same spec to `plan_backtest`. Otherwise show `requested`, `allowed`,
  `excess` and `reduction_conditions` to the user and let them choose: a shorter range, coarser
  intervals or fewer markets. Splitting a period into independent runs restarts each run's cash and
  policy state.
- A too-large request still answers with exit 0 and `within_limits:false`.
- `backcraft preflight --request spec.json` computes the same offline, with no server and no data root.
- Sending the `plan_backtest` wrapper is refused: `unknown field request_id` (`CONTRACT_PARSE`).
- A spec whose `market_rules.valid_range` does not cover the range fails with
  `UNVERIFIED_MARKET_RULES: rules do not cover evaluation range`.

Schema: [`schema/tools/preflight_backtest.json`](schema/tools/preflight_backtest.json).
