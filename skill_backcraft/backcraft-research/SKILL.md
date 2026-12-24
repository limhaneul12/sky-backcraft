---
name: backcraft-research
description: Preflight Sky Backcraft policy sweeps before creation and plan/run walk-forward, batch, shared-capital and regime comparison research. Use backcraft-experiment for simple policy, collection and backtest work; use backcraft-results for analyzing existing results and receiving files.
---

# Backcraft research suite

Run robustness and regime research in a **falsifiable form**. Every run is a simulation on Upbit public
data, long/cash, with no real orders. Do only the requested stages: a "plan it" request ends at the plan.

Use [backcraft-experiment](../backcraft-experiment/SKILL.md) for a single policy, collection, backtest or
paper session (including multi-timeframe data and warmup), [backcraft-results](../backcraft-results/SKILL.md)
for detailed accounting and file receipt, and [backcraft-connect](../backcraft-connect/SKILL.md) for the
connection and anything LIVE.

## Surfaces

All tools here are on the CLI lane: `backcraft call <tool> --request <file | -> [--wait]` on the server host
(use `--wait` / `--wait-job` to wait for async job completion; screen candidate `KRW-*` markets first with
[market_screener_query](../cli_skill_guide/market_screener_query.md)). Discover
with `backcraft tools` and `backcraft tool-schema <tool> --action <name>` (`research_suite` is about 17 KB,
so ask for one variant), and read each tool's page before its first call (manual: [CLI.md](../cli_skill_guide/CLI.md)).
Check limits and build identity with CLI [lab_status](../cli_skill_guide/lab_status.md); a past CI `VERIFIED` does not
carry over to the current server. Without a shell on the server host, hand the exact command, typed request
JSON and prior plan/policy references to the host executor, and **never** include trading tokens or Upbit API
keys in the handoff. While a server owns the data root never run offline direct-open
commands (`backcraft backup`, `backcraft restore`) against it or touch SQLite.

Research needs no trading permission and uses the CLI lane only; never attach Trading MCP control
credentials or mutate trading state for research.

## 1. Parameter sweep: preflight before creation

1. [policy_write](../cli_skill_guide/policy_write.md) `preflight` with `request_id`,
   `rules_template` (compact `RULES` template with `${param}` placeholders + optional `decision_interval`),
   and `mode` (grid axes or explicit tuples; values are typed, e.g. `{"integer":20}`, `{"float":1.5}`). It creates nothing. Add the
   optional `research:{experiment,design,cost_sweep}` to size the joint study with a real v3 experiment.
2. Read `candidate_count` (an upper bound when `candidate_count_exact:false`), fold/market/cost counts,
   `estimated_model_count`, `estimated_event_count`, `resource_admissible`, `reject_reason`,
   `estimates_saturated`. A huge grid is rejected before expansion; never create candidates to find out.
3. If creation was requested and the result is admissible, call `sweep` with the same content and a new
   `request_id` (materialization limit 32 candidates; the server decides).
4. Keep every returned `revisions[].reference` (`{policy_id, revision_id, definition_digest}`) in full: they
   become the suite's `policy_selections`. Identical definitions are reused (`plan.duplicates_suppressed`);
   matching parameter values under a different template are not the same policy.

## 2. Research suite: always plan first

The suite accepts only the v3 template: `schema_version: "3.0"`,
`policy_selections: [exact references]`,
`causal_execution: "DECLARED_POLICY_WARMUP"`, decimals as strings. Size a single `ExperimentSpec` first with
[preflight_backtest](../cli_skill_guide/preflight_backtest.md) when useful.

1. [research_suite](../cli_skill_guide/research_suite.md) `plan`. Limits: runs 64, comparison cells 256, folds 12,
   cost scenarios 4, aggregate run events default 400,000 (configurable `400,000..=1,000,000` in Desktop Settings; per-model `100,000..=1,000,000`).
2. `admission: rejected` is a normal answer: show the overage numbers and the `suggestions`. A market split
   preserves selection meaning; a candidate split or scenario reduction changes selection aggregates, so
   relay that warning and let the user choose unless a range is already approved. Never change the research
   meaning yourself.
3. If running was requested and admission allows, `create` with the same request. A dynamic cost model
   (`costs.dynamic`) cannot be combined with a cost sweep.
4. Read progress with `get`, `cases`, `comparisons`; `pause`/`resume` only on request. Walk-forward fixes each
   fold's winner strictly on its selection window, then evaluates; a fixed winner never changes. Report
   `assumptions_provenance` (frozen cost, fill, participation, latency and market-rule provenance),
   `selected_folds` with `eligible_candidates` and `eliminated_candidates[]` (`reason_code`, `detail`,
   `selection_rank`), and `winner_consistency_ratio`.

## 3. Shared-capital portfolio (one cash pool)

1. Freeze a plan with `capital_mode: "SHARED_PORTFOLIO"` and the evaluation range via
   [plan_backtest](../cli_skill_guide/plan_backtest.md); never reuse an independent-mode plan. Exactly one admitted
   strategy per market, and the plan's markets must match the portfolio assets.
2. [portfolio_backtest](../cli_skill_guide/portfolio_backtest.md) `create` with `plan_id`/`input_digest` exactly as
   returned, the portfolio (`initial_cash`, per-asset `max_weight`, risk caps, arbitration) and optional
   `split_at_utc` (an interior close of the shared decision grid; one continuous ledger). Constraints: gross
   + reserve ≤ 1, zero latency, passive fill policies unsupported; protection rules match independent runs.
3. Optional regime gate: the classifier parameters are part of identity, so a matching revision string
   alone is not the same classification. The gate only enables, disables or caps strategies, never places
   orders. For safe cash set `unknown` to DISABLED; never change a gate the user froze.
4. Read the portfolio `run_id` from the attempt's terminal output in [job_control](../cli_skill_guide/job_control.md).
   On `OUTCOME_UNKNOWN` or timeout reuse the original `request_id` and read back; never resubmit under a new
   ID or cancel because observation expired.
5. Read results through [result_query](../cli_skill_guide/result_query.md) `portfolio_summary` (which discloses
   `execution_constraints`: `fill_model`, `configured_latency_bars`, `passive_limit_supported`) and the other
   portfolio/regime projections; `portfolio_backtest` `get`/`facts`/`list` give the stored facts.
   `UNAVAILABLE` (missing projection, regime not configured) is never zero P&L.

## 4. Interpretation

- Never judge by total return alone: compare MDD, turnover, rejected-signal reasons and benchmark excess.
  After a sweep or repeated search pass the cumulative `trial_count` to `result_query` `diagnostic_digest`
  and report `psr`, `dsr` and `overfit_risk`.
- Rejected signals record capital constraints (`INSUFFICIENT_CASH`, `GROSS_EXPOSURE_CAP`, ...), not failures.
- Regime comparisons run always-on and gated side by side on the same period, costs and frozen plan, with
  UNKNOWN spans and per-label trades/fees/transitions. Never hardcode regime conditions or swap the
  classifier.
- `EXPLICIT_SCENARIO` market rules are unverified assumptions; every result is `SIMULATED_ONLY`.

## 5. Safety and stop conditions

- No real orders, account access or private APIs.
- Live-market validation of a research strategy uses CLI `paper_session_write` / `paper_review_query`.
  **Never start a `MOCK` session** with `automation_session_write`; that tool is real-account `LIVE` only.
- Ask only for missing inputs (range, market, policy reference, capital, constraints); never reconfirm
  given ones. Add no out-of-scope features (orderbook L2, shorts, real orders, ML classifiers).

## Report

Preflight counts and admission, created revision references, suite/portfolio IDs and job states,
provenance and elimination reasons, the interpretation with its limits, and anything blocked or unconfirmed.
Schemas: [policy_write](../cli_skill_guide/schema/tools/policy_write.json),
[sweep preflight](../cli_skill_guide/schema/sweep-preflight-report.json),
[research_suite](../cli_skill_guide/schema/tools/research_suite.json),
[suite request](../cli_skill_guide/schema/research-suite-request.json),
[result_query](../cli_skill_guide/schema/tools/result_query.json),
[portfolio summary](../cli_skill_guide/schema/portfolio-result-summary.json),
[regime summary](../cli_skill_guide/schema/portfolio-regime-summary.json).
