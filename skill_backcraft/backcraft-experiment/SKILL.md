---
name: backcraft-experiment
description: Plan and run Sky Backcraft Upbit data collection and scheduled collection, policy versions, multi-timeframe backtests and paper sessions. For analyzing existing results use backcraft-results; for candidate sweeps, walk-forward and shared-capital research use backcraft-research.
---

# Backcraft experiment execution

Freeze the requested policy, period and assumptions exactly and build a reproducible historical backtest
or paper session on Upbit public data (all listed `KRW-*` spot markets, long/cash). Nothing here touches a
real account or order.

Use this skill for one policy, one plan, one collection or one paper session. Use
[backcraft-research](../backcraft-research/SKILL.md) for sweeps, walk-forward and shared-capital
portfolios, [backcraft-results](../backcraft-results/SKILL.md) to analyze finished runs, and
[backcraft-connect](../backcraft-connect/SKILL.md) for connection problems and every LIVE write.

The pipeline: **(1)** policy authoring (`policy_write`) → **(2-A)** historical backtest (`plan_backtest` /
`run_backtests`) → **(2-B)** real-time paper session (`paper_session_write`) → **(3)** LIVE automation
(`automation_session_write`, real account, MCP). Do only the stages requested: a "save this policy"
request ends at the saved revision.

## Surfaces

Every tool in stages 1 and 2 is on the CLI lane: run `backcraft call <tool> --request <file | -> [--wait]`
on the server host (pass `--wait` or `--wait-job [--timeout-secs <1..=3600>]` to wait for async jobs to
reach a terminal state) and read the tool's page before its first call (links below; manual:
[CLI.md](../cli_skill_guide/CLI.md)).
Discover with `backcraft tools` and `backcraft tool-schema <tool> --action <name>` (full schemas are large,
`policy_write` is about 40 KB). Without a shell on the server host, hand the exact command and typed request
JSON to the host executor as [backcraft-connect](../backcraft-connect/SKILL.md) describes, and
**never** include trading tokens or Upbit API keys in the handoff. While a server owns the data
root never run offline direct-open commands (`backcraft backup`, `backcraft restore`) or touch SQLite.

## 0. Check before running

1. CLI [lab_status](../cli_skill_guide/lab_status.md): `code_revision`, `source_digest`, `implementation_status`,
   market scope and limits. Use only actions the server offers; `VERIFIED` is build evidence, not
   profitability.
2. Only when running an experiment, confirm market, UTC `[start,end)`, data/decision/execution intervals,
   warmup, policy revision, initial capital, costs, fill/terminal rules and market-rule assumptions. Ask
   only for what is missing; never reconfirm what the user gave. Convert KST to UTC without changing the
   period. Never adopt dates, fees or tick rules from examples as facts.
3. Amounts, quantities, weights and bps are decimal strings. Never invent tunnel addresses, past
   run/dataset IDs or keys.
4. Markets: `1..=20` per collection, schedule, experiment, portfolio or paper session (`MAX_MODELS = 84`).
   Screen all listed Upbit `KRW-*` markets by 24h turnover, change rate, intraday volatility range, or
   spread with [market_screener_query](../cli_skill_guide/market_screener_query.md), and inspect names,
   `investment_warning`/`caution` and authoritative `tick_size_krw` with
   [market_catalog_query](../cli_skill_guide/market_catalog_query.md). Tick size, quantity step and minimum order
   remain explicit experiment inputs; say when assumptions differ from real rules, because that weakens the
   fill simulation.

## 1. Select or author a policy

1. [policy_query](../cli_skill_guide/policy_query.md) `list`, then `get` the exact definition. Keep the full
   `{policy_id, revision_id, definition_digest}` for every execution reference.
2. Run-only request: do not modify the policy. Modification: copy the whole definition, change only the
   intended part, and call [policy_write](../cli_skill_guide/policy_write.md) `revise` with the current
   `expected_parent_revision_id` and a new `request_id`; a new policy is `create`.
3. Parent conflict: compare the read original, the intended change and the latest head. Reapply only
   independent changes on the latest parent with a new `request_id`; if the same field or related
   conditions conflict, show the difference and let the user choose. Never rewrite existing revisions.
4. Policies are authored as finite `RULES` JSON DSL programs (`family` is `OTHER`); never Python/Rust/SQL. Before hand-writing a nested AST, use
   `policy_write` `compile_preview` (compact expressions → validated `PolicyDefinition`, minimum
   `warmup_bars`, `condition_roles`, `static_warnings`, no storage). Window indicators accept any OHLCV /
   turnover series (`open`, `high`, `low`, `close`, `volume`, `quote_turnover`, e.g. `sma(volume, 20)`,
   `z_score(quote_turnover, 20)`) plus rolling `vwap(N)`; expanded limits allow up to 512 AST nodes,
   depth 20, 48 indicators/rules, 24 states, and 60,000 window slots. The operator catalog (price/volume,
   moving averages, volatility, Bollinger, MACD, VWAP, position/time, cost and liquidation P&L, watermarks,
   candle microstructure, fill events) is in the [definition schema](../cli_skill_guide/schema/policy-definition.json).
5. For short-term `RULES` policies declare exit rules first (stop-loss, trailing, take-profit, maximum
   holding time) so entries cannot shadow them. The first matching rule wins and state updates read the
   previous state. `HOLD` keeps the actual held weight, not an unfilled target; express memory as explicit
   state (`GLOBAL`, or `EPISODE`, which resets on re-entry and in cash). Fill-event operators read 0 while
   flat, so a custom rule-based cooldown needs a `GLOBAL` counter (for hard-stop re-entry cooldowns in
   backtests or paper sessions, `protection.reentry_cooldown_bars` `1..=1440` is supported directly).
6. Re-read the returned revision. New experiments with declared warmup use schema `3.0`,
   `policy_selections: [exact references]`, `causal_execution: "DECLARED_POLICY_WARMUP"`.
   Schema `2.0` reproductions omit `causal_execution`.

Multi-timeframe and cross-market rules: an indicator's `source_interval` (`m1`..`d1`) and optional
`source_market` read only completed bars closed at or before the decision time; missing constituents and
partial bars are never interpolated. Secure warmup per `(source_market, source_interval)` (50 M1 bars do not
warm an H1 EMA50); a backtest referencing another market must include its datasets or it fails closed with
`BLOCKED_DATA`.

## 2. Data, plan, run

1. [dataset_query](../cli_skill_guide/dataset_query.md) for an existing snapshot covering range, interval and
   warmup; otherwise submit an explicit request to [collect_data](../cli_skill_guide/collect_data.md). Markets are
   checked against the live catalog when the job runs, so delisted markets fail inside the job.
2. Take the `dataset_id` from the job's terminal output and check coverage and quality. A maintenance
   match does not clear `UNKNOWN` or `BLOCKED_DATA`; never pass with interpolation, deleted times or fake
   bars. Upbit emits no candle for a minute without trades (`ZERO_VOLUME`): the dataset stays `READY`, but
   a hole inside an execution window blocks that model at plan time, so pick windows that avoid the spans
   and report which you avoided.
3. Size first with [preflight_backtest](../cli_skill_guide/preflight_backtest.md) (pure computation on an
   `ExperimentSpec`: `within_limits`, `exceeded_limits`, `segment_mode_guidance`; default limits
   `model_events = 100,000` / `run_events = 400,000` are configurable up to `1,000,000` by the owner in
   Desktop Settings `서버 · 시스템`).
4. Submit the full request to [plan_backtest](../cli_skill_guide/plan_backtest.md). Read `admissions`, `warnings`,
   `active_limits`, `request_size`; relay requested/allowed/excess and the ways to reduce. Splitting,
   shortening or excluding markets/policies happens only on the user's instruction or agreed scope, as a
   new request. Several independent runs each restart from cash, so never report them as one continuous
   experiment; to split inside one continuous run set `split_at_utc` in `run_backtests` (an interior open on
   an `execution_resolution` boundary; one ledger and one end-of-period accounting; the event limit does not
   rise).
   Fill policies (`ExperimentSpec.execution`): `NEXT_BAR_OPEN`, buy-only `PASSIVE_BUY`, two-sided
   `PASSIVE_LIMIT`. Optional `ExperimentSpec.protection` freezes intrabar OCO stop-loss, take-profit,
   trailing stops and optional `reentry_cooldown_bars` with an explicit `intrabar_path`.
5. Never drop blocked models silently or fabricate evidence.
6. Independent models: [run_backtests](../cli_skill_guide/run_backtests.md) with `{request_id, plan_id, input_digest}`
   exactly as the plan returned. Shared cash (`SHARED_PORTFOLIO`) goes through backcraft-research; a sum
   of independent accounts is never a shared portfolio.

## 3. Jobs and retries

- Progress is [job_control](../cli_skill_guide/job_control.md) polling (`transport.progress_stream=false`). A
  submit response is not completion: confirm the attempt's terminal state and output, and distinguish
  `PARTIAL`, `BLOCKED`, `FAILED`, `CANCELLED`, `INTERRUPTED` from `COMPLETED`.
- Poll at intervals within a finite window; when it ends, record job ID and state. Do not cancel because
  observation expired.
- `request_id` is the idempotency key of one normalized request; new content needs a new ID. On timeout or
  `OUTCOME_UNKNOWN`, reuse the same `request_id` and read back (`job_control(get)`, `action: "request"`,
  `history_query`); never resubmit under a new ID.
- `retry` makes a new attempt: only after checking the cause, a finite number of times, in scope.
  `cancel` is a request until the terminal state is confirmed.
- Read counts with `count_unit`; `null` is not 0. On a refusal read the hint (`error_code`, `retryable`,
  `offending_field`, `requested`, `allowed`, `minimal_fix_hint`) and apply the minimal fix; never bypass
  file/queue/event limits or replace missing inputs with empty ones. Inputs of queued/running jobs are
  delete-protected ([input protection](../../docs/mcp_guide/recorded-decisions-and-input-lifetime-2026-10-24.md)).

## 4. Scheduled collection

1. [collection_schedule](../cli_skill_guide/collection_schedule.md) `create` with market, interval, lookback,
   cadence (floor 60 s), retry and optional freshness policy. It collects completed candles while the
   server runs; it is not a realtime orderbook or push.
2. `list`/`get` to inspect; `freshness` to check, with `probe_source` only to tell source delay from
   collector delay. A missing latest boundary alone is not a gap.
3. Recovery belongs to the scheduler: read `recovery_state` with its failure class, attempts and pending
   gap, and call recovery complete only when the schedule is `active` and the per-market gap is gone.
   Never create duplicate collect jobs or retry/cancel schedule-owned jobs; after fixing a permanent config
   error, resume within scope.
4. Read `mutation_outcome` on pause/resume; on a lost response or `RECONCILIATION_REQUIRED`, `get` first.
   Never work around it with a new schedule.

## 5. Real-time paper session

1. Check startability and presets (including `"upbit-krw-spot-realistic"` with `5 bps` fees, `5,000 KRW`
   min order, 11 Upbit KRW tick bands, and live orderbook VWAP defaults) with
   [paper_session_query](../cli_skill_guide/paper_session_query.md) `start_options`.
2. Start with [paper_session_write](../cli_skill_guide/paper_session_write.md) (exact `policy_ref`, `1..=20` markets,
   virtual accounts only, plus optional `orderbook_execution` for immediate live-bar orderbook VWAP fills
   with automatic causal `NEXT_BAR_OPEN` fallback on historical catch-up bars, and optional `protection` for
   intrabar OCO hard stop-loss / take-profit / trailing stop / re-entry cooldown parity with backtests).
   Protection exits settle on completed live bars (paused/recovering sessions advance trailing peaks without
   trading, and `"upbit-krw-spot-realistic"` defaults synthetic slippage to `0` so set non-zero `slippage_bps`
   for conservative stop-fill modeling). The session receives completed bars over the Upbit WebSocket and,
   after a disconnect or restart, causally backfills the gap via REST before returning to WebSocket.
3. `RECOVERY_REQUIRED` causes differ: `FEED_GAP` is unconfirmed or broken continuity that needs
   investigation; verified exchange no-trade/maintenance spans are stored as `ProviderAbsenceSpan`, and
   `PROVIDER_GAP` blocks only when that proof is missing or contradicted. A thin reference market
   (`source_market`) makes sessions wait or stop more often. Never fill or skip a gap to keep it moving.
4. Review stored decisions with read-only [paper_review_query](../cli_skill_guide/paper_review_query.md)
   (backcraft-results describes the review workflow).

## 6. Handing over to LIVE

Moving a strategy to the real account is a separate, owner-approved step run through MCP; follow
[backcraft-connect](../backcraft-connect/SKILL.md) "LIVE writes". A research or paper request is never
approval to start LIVE or turn sending ON. **Never start a `MOCK` session**: `MOCK` automation is retired;
paper uses `paper_session_write`, and `automation_session_write` is real-account `LIVE` only. What a LIVE
start must already have:
- an adoption approval (`automation_adoption_write`) when the account policy is `ENFORCE_LIVE_APPROVAL`,
  and a capital allocation (`automation_capital_write`); without one the session never buys
  (`CAPITAL_ALLOCATION_REQUIRED`).
- `risk.hard_stop_loss_bps` plus the orderbook guard (`max_orderbook_age_seconds`, `max_spread_bps`,
  `max_estimated_slippage_bps`), never filled in by the server.
- approval expiry (`APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED`) and loss limits block new buys only; risk-reducing
  exits continue.
- `automation_session_write(action="set_window")` replaces both `active_from` and `active_until`, takes
  whole-second UTC timestamps with `active_from < active_until` and `active_until > now`, and requires
  `hard_stop_loss_bps` when a bound is set; outside it buys hold (`OUTSIDE_ACTIVE_WINDOW`), and after
  expiry a holding session is never force-sold, so the stop and risk-reducing exits keep running.
- protection is read from `dashboard.protection_availability` and watched off-host with
  `scripts/python/protection_watch.py`; fills are ordered by `receipt_sequence`.

LIVE execution requires loopback Trading MCP (`backcraft mcp-stdio --role control`) and an owner-enabled
Desktop `LIVE SEND` switch (`live_order_control(enable)` is Desktop-only). Never mutate trading state for
research.

## Report

Match the report to the stages done: policy revision; dataset and job IDs; run/job ID, revision, input
digest, assumptions and completed/blocked model counts; paper session ID and state. Separate failed or
unconfirmed scope; never call profitability verified.

## Reference material

[Operator guide](../../docs/operator/operator-guide.md), [plan schema](../cli_skill_guide/schema/tools/plan_backtest.json),
[collection example](../../docs/operator/examples/collect-h1.json), [experiment example](../../docs/operator/examples/plan-h1.json),
[EMA crossover policy](../../docs/operator/examples/policy-create-custom.json),
[Exit-First MTF policy](../../docs/operator/examples/policy-create-daytrader-rules.json) (examples are not
recommendations), [schedule record](../cli_skill_guide/schema/collection-schedule-record.json),
[freshness response](../cli_skill_guide/schema/collection-freshness.json).
