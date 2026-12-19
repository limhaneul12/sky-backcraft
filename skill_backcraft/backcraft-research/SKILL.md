---
name: backcraft-research
description: Preflight Sky Backcraft policy sweeps before creation and plan/run walk-forward, batch, shared-capital and regime comparison research. Use backcraft-experiment for simple policy, collection and backtest work; use backcraft-results for analyzing existing results and receiving files.
---

# Backcraft research suite

Run robustness and regime research in a **falsifiable form**. Every run is a simulation on
Upbit public data, long/cash only, with no real orders.
Do only the requested stages. If only a plan is requested, do not continue to create.

## Connection and request check

- First verify live exposed tool names on the connected MCP, then call `lab_status` to check `scope.private_api`, `cli_only_tools`, and limits.
  Tools in `lab_status.cli_only_tools` follow "Tools run through the CLI" below.
  Research work needs no trading permission, but on the production trading server any owner-approved connection holds full control and its consent opens the shared managed live-order send switch; do not mutate trading state for research or inspection.
  Do not invent temporary tunnel addresses or past run/dataset/policy IDs.
- Confirm the current server's schema/actions and build identity. Do not carry a past CI VERIFIED over to the current server. Do not run an action the server does not offer just because a document mentions it.
- research suite accepts only the **v3 template** (`schema_version: "3.0"`, `strategies: []`,
  `policy_selections: [exact references]`, `pit_policy:"STRICT_PIT"`,
  `causal_execution:"DECLARED_POLICY_WARMUP"`).
  Put amounts, weights and bps as decimal strings.
- To check the model/run event size and limits of a single `ExperimentSpec` before planning, use `preflight_backtest` (`backcraft call preflight_backtest`, or `backcraft preflight --request <spec>`, which does the same computation without a server). It is a pure computation that reads or writes no DB, plan or job, and returns `within_limits`, `exceeded_limits`, `segment_mode_guidance`.

## Tools run through the CLI

- `policy_write`, `plan_backtest`, `preflight_backtest`, used together with this skill's `research_suite` and `portfolio_backtest`, are not in the public MCP list (`lab_status.cli_only_tools`). Run them with the `backcraft` CLI in a shell on the computer that hosts the server. On a connection where `cli_only_tools` is empty, call them directly over MCP. Call `result_query`, `job_control` etc. over MCP; the same names also work with `backcraft call`.
- If `backcraft` is not on `PATH`, the desktop app's copy is `~/Applications/Sky Backcraft.app/Contents/MacOS/backcraft`.
- `backcraft tools`: prints one line per tool: name, `read`/`write`/`destructive`, summary.
- `backcraft tool-schema <tool> [--action <name>] [--pretty]`: input JSON Schema on one line (`--pretty` indents). `research_suite` is about 17 KB, so view only the variant you need, e.g. `--action plan`.
- `backcraft call <tool> --request <file | -> [--pretty]`: write the request JSON to a temp file and pass its path, or pass it on stdin with `--request -`. On success it writes one line of result JSON to stdout and exits 0 (`--pretty` indents). A tool error writes JSON to stderr (always `{"tool","code","error","hint"}`, where `code` is the JSON-RPC code for a protocol error such as a malformed request (-32602), `null` for a tool error; an argument that does not parse carries `hint.error_code:"CONTRACT_PARSE"` and `hint.offending_field`) and exits 1. `admission: rejected` from `plan` is not an error; it is a normal response with exit code 0.
- The data root is `--data-root`, else a non-empty `BACKCRAFT_DATA_ROOT`, else `data` if a server runs there (`data/.cli-endpoint.json` exists), else the desktop app's root `~/Library/Application Support/Sky Backcraft/research` if its server runs, so the desktop app needs no flag or variable. The CLI finds the running server through `.cli-endpoint.json` in that root. With no server you get `NETWORK_UNAVAILABLE: no running backcraft server owns data root …`; tell the user. If HTTP proxy variables are set, `NO_PROXY=127.0.0.1` is required.
- Read the tool's reference before the first call: [research_suite](references/cli-research_suite.md), [portfolio_backtest](references/cli-portfolio_backtest.md), [policy_write](../backcraft-experiment/references/cli-policy_write.md), [plan_backtest](../backcraft-experiment/references/cli-plan_backtest.md), [preflight_backtest](../backcraft-experiment/references/cli-preflight_backtest.md).
- Separate CLI-capable host agents (which run `backcraft tools`, `backcraft tool-schema`, and `backcraft call` on the server host) from remote-MCP-only agents: an agent without a shell on the server host delegates CLI-only steps to the designated host executor with the exact command, typed request JSON, and prior plan/policy references, and asks them to paste back the result. Do not pretend to have run it or substitute another MCP tool, and **never** include trading tokens, Upbit API keys, or owner approval codes in handoff artifacts.

## 1. Parameter sweep — preflight before creation

1. First call `policy_write(action="preflight")` with request_id/family/template/mode. This call creates no policy revision. If only a plan was requested, report the result here.
2. Below is an S2 example; replace with the user's parameters. A SweepValue is `{"integer":20}` or `{"float":0.5}`, not a bare number. Supported parameters/types follow the schema and validation result.

```json
{
  "action": "preflight",
  "request_id": "example-s2-preflight",
  "family": "S2",
  "template": {"kind": "S2", "entry_length": 20, "exit_length": 10},
  "mode": {
    "kind": "grid",
    "axes": {
      "entry_length": [{"integer": 20}, {"integer": 55}],
      "exit_length": [{"integer": 10}, {"integer": 20}]
    }
  }
}
```

The tuples wire format is `{"kind":"tuples","tuples":[{"entry_length":{"integer":20},"exit_length":{"integer":10}}]}`.

3. To also check joint research size, add the optional `research:{experiment,design,cost_sweep}`. Use an existing valid v3 experiment and suite geometry. Do not read a context-free number as the full fold/market/cost budget of the real request.
4. Read candidate_count/exact_tuple_count/market_count/fold_count/cost_scenario_count/estimated_model_count/estimated_event_count/resource_admissible/reject_reason. `candidate_count_exact:false` means an upper bound on unique candidates; also relay `estimates_saturated`/notes. A huge grid is rejected before expansion, so do not create candidates in the DB first to check.
5. If creation was also requested and the result is admissible, call `action:"sweep"` with the same content. The action changes, so use a separate request_id. The current materialization limit is 32 candidates; final server admission decides.
6. From the returned `PolicySweepResult`, keep each `revisions[].reference`
   (`{policy_id, revision_id, definition_digest}`) in full. These become
   the suite template's `policy_selections`.
7. Reuse candidates whose fully applied immutable definition is identical. Read the duplicate count from `plan.duplicates_suppressed`. Do not treat a different template as the same policy just because some parameter assignments match.

## 2. Research suite — always plan first

1. Send the request to `research_suite` with `action: "plan"` and read the report.
   It returns `candidates/markets/folds/cost_scenarios/planned_runs/comparison_cells/
   estimated_run_events/estimated_storage/admission/suggestions`.
   Run limits: runs 64, comparison cells 256, folds 12, scenarios 4,
   aggregate run events 400,000.
2. If `admission: rejected`, show the user the overage reasons as numbers and
   propose a split following `suggestions`. **A market split preserves
   selection meaning**, but a candidate split or scenario reduction changes
   selection aggregates: relay the warning verbatim and, unless an adjustment range is already approved, ask the user to choose. Do not change
   research meaning automatically.
3. If running was also requested and admission allows it, run `action: "create"` with the same request. If the template has a dynamic
   cost model (`costs.dynamic`), it cannot be combined with a cost sweep (create
   rejects it) — sweep with a fixed model or omit the sweep.
4. Progress reads: `get` (summary: `status`, `completed_runs`, `total_candidates`, `assumptions_provenance` — frozen cost model, fill model, participation cap, latency, and market-rule provenance — `selected_folds` with `total_candidates`, `eligible_candidates`, `eliminated_candidates[]` (`reason_code`, `detail`, `selection_rank`), and `winner_consistency_ratio` — consistency ratio of the most-selected candidate across completed evaluation folds), `cases`,
   `comparisons` (net_pnl/MDD/turnover per fold, scenario and candidate), `pause`,
   `resume`. Walk-forward fixes the winner per fold strictly on the selection window (future-bar invariant), then
   runs evaluation. Evaluation of a fold whose winner is fixed is
   reinterpreted without changing the winner.

## 3. Shared-capital portfolio (one cash pool)

1. Set `capital_mode:"SHARED_PORTFOLIO"` explicitly in the experiment and freeze a plan that includes the evaluation range with `plan_backtest`. Do not submit an existing independent-mode plan to this path as is. The portfolio
   requires **exactly one admitted strategy per market**, so make the plan's markets and
   the portfolio assets match.
2. Send to `portfolio_backtest` as `{action:"create",request:{...}}`:
   - `request_id`, `plan_id`, `input_digest` (exactly as returned by the plan)
   - `portfolio`: `initial_cash`, `assets[].market/max_weight`, 
     `risk{max_gross_exposure, min_cash_weight, drawdown_stop}`,
     `arbitration` (default PRIORITY; PRO_RATA/SCORE_RANKED optional)
   - Optional `split_at_utc`: must be an **interior close** of the shared `decision_interval` grid (`range.start() < split_at_utc < range.end() - decision_interval`, aligned to both `decision_interval` and `execution_resolution`). The first segment evaluates the boundary decision and the second settles pending intents, continuing shared cash, strategy and regime state. The summary records `split_at_utc`; the internal split does not raise the single-run event limit (distinct from the `execution_resolution` interior open of an independent `BACKTEST`).
   - Constraints: gross + reserve ≤ 1, `latency_ms` 0, passive fill policies (`PASSIVE_BUY`/`PASSIVE_LIMIT`) unsupported. `ExperimentSpec.protection` (`PositionProtectionPolicy`: `hard_stop_loss_bps`, `take_profit_bps`, `trailing_stop_bps`, `intrabar_path`) is supported with the same OCO protection rules as an independent backtest.
3. Optionally add a `regime` gate: `classifier` (revision string,
   sma_long/sma_mid/sma_short, slope/vol/atr lookback, optional
   high/low_vol_annualized) and `rules` (each of trend_up/trend_down/chop/unknown is
   `{kind:"ENABLED"}` | `{kind:"DISABLED"}` | `{kind:"REDUCED_EXPOSURE",max_weight:"..."}`). Intervals before warmup completes use the UNKNOWN rule.
   The gate only turns strategies on/off and caps exposure; it creates no arbitrary
   orders. For safe cash, set DISABLED on unknown; do not change a gate the user froze. The full classifier parameters are part of identity, so do not treat a matching revision string alone as the same classification.
4. For a submitted job, read the terminal output of that attempt in `job_control(get)` to get the portfolio run_id. On uncertain outcomes (`OUTCOME_UNKNOWN`/timeout), reuse the original `request_id` and perform durable readback (`job_control(get)` / `action: "request"`). Do not resubmit under a new `request_id` or cancel on observation expiry alone.
5. Existing reads: `get` (summary: status, totals — terminal_equity/total_return/
   max_drawdown/turnover/total_fees/price_cost_drag/exposure_seconds/
   rejected_signals/rejection_reasons — and benchmarks: CASH, per-asset
   B&H, static allocation), `facts` (kind: intent/fill/rejection/mark,
   offset/limit pages), `list`.
6. Read research projections through public `result_query` `portfolio_summary` (which explicitly discloses `execution_constraints`: `fill_model: "NEXT_BAR_OPEN"`, `configured_latency_bars: 0`, `passive_limit_supported: false`), `portfolio_equity`, `portfolio_allocations`, `portfolio_rebalances`, `portfolio_contributions`, `regime_timeline`, `regime_summary`. Follow the page's next_offset. Distinguish AVAILABLE data from UNAVAILABLE reason; do not read a missing existing projection or an unset regime as zero P&L. Detailed accounting and file receipt follow [backcraft-results](../backcraft-results/SKILL.md).

## 4. Interpretation rules

- **Do not judge success by total return alone.** Look at MDD reduction, turnover, rejected
  signal reason distribution and excess over benchmarks together. After a candidate sweep or repeated search, pass the cumulative number of tried candidates (`trial_count`) to `result_query({action:"diagnostic_digest", run_id, model_id?, trial_count})` and check the multiple-testing-adjusted metrics **Probabilistic Sharpe Ratio (`psr`)**, **Deflated Sharpe Ratio (`dsr`)** and `overfit_risk`.
- A rejected signal is not a failure but a record of a capital constraint. Read capital allocation bottlenecks from
  the reasons in `rejection` facts (INSUFFICIENT_CASH, GROSS_EXPOSURE_CAP etc.).
- For a regime gating comparison, run always-on vs gated side by side over the same period and costs and
  present return/MDD/turnover side by side. For example, compare S2 always-on with TREND_UP-only under the same frozen plan/portfolio assumptions and also show UNKNOWN intervals and per-label trades/fees/transitions. Do not hardcode regime conditions into the engine or swap the classifier.
- If market rules are EXPLICIT_SCENARIO, state (in the user's language) that they are an unverified assumption before interpreting results.
  Every result is a SIMULATED_ONLY simulated run.

## 5. Safety rules

- Do not request real orders, account access or private APIs, and do not mutate trading state for research/inspection.
- External Evidence registration through MCP is retired and not offered; do not try to call it.
- To validate a research strategy against the live market, use CLI/Desktop `paper_session_write` and `paper_review_query` (Upbit WebSocket realtime + automatic REST backfill on disconnect/restart). **Never start `MOCK` mode in `automation_session_write`** (`automation_session_write` is for real-account `LIVE` only; `MOCK` creation is retired).
- If a server is running on the same data root, use only `backcraft call`/`tools`/`tool-schema`, which send requests to that server.
  Do not run `backcraft research-suite`, `policy-write`, `storage-maintenance` etc., which open the root directly, and do not
  modify SQLite directly.
- Do not reconfirm a period, market or parameter the user already specified. Ask only for missing required
  inputs (range, market, policy reference, capital, constraints).
- Do not add out-of-scope features (L2 orderbook, short, real orders, ML classifier) on your
  own.

## Read only what you need

- Candidate request and preflight: [policy-write](../../docs/schema/policy-write.json), [preflight report](../../docs/schema/sweep-preflight-report.json).
- Suite plan and run: [action](../../docs/schema/research-suite-action.json), [request](../../docs/schema/research-suite-request.json).
- Shared results: [result-query](../../docs/schema/mcp-result-query.json), [summary](../../docs/schema/portfolio-result-summary.json), [regime summary](../../docs/schema/portfolio-regime-summary.json).
- MTF data and warmup follow [backcraft-experiment](../backcraft-experiment/SKILL.md); OAuth scopes, CLI routing, and LIVE connection checks follow [backcraft-connect](../backcraft-connect/SKILL.md). Outside the repository, read the actual MCP contract and do not assume relative documents that are absent.
