---
name: backcraft-results
description: Query existing Sky Backcraft backtest, portfolio, regime, paper and LIVE results with costs and attribution, review recorded decisions and settlements, and receive and verify export files. Does not start runs or change policies, data or trading state.
---

# Backcraft result analysis, review and file receipt

Explain existing runs and sessions exactly. Deliver files only **after the client actually received and
verified them**. An analysis request never starts a backtest, changes a policy, or turns anything ON.

Use [backcraft-experiment](../backcraft-experiment/SKILL.md) or
[backcraft-research](../backcraft-research/SKILL.md) to produce new results, and
[backcraft-connect](../backcraft-connect/SKILL.md) for the connection and every LIVE write.

## Surfaces

- CLI lane (`backcraft call <tool> --request <file | ->` on the server host; discover with `backcraft tools`
  and `backcraft tool-schema <tool> --action <name>`; manual [CLI.md](../cli_skill_guide/CLI.md)):
  [history_query](../cli_skill_guide/history_query.md), [result_query](../cli_skill_guide/result_query.md),
  [portfolio_backtest](../cli_skill_guide/portfolio_backtest.md), [artifact_query](../cli_skill_guide/artifact_query.md),
  [export_report](../cli_skill_guide/export_report.md), [job_control](../cli_skill_guide/job_control.md),
  [verify_run](../cli_skill_guide/verify_run.md), [paper_session_query](../cli_skill_guide/paper_session_query.md),
  [paper_review_query](../cli_skill_guide/paper_review_query.md),
  [decision_analysis_query](../cli_skill_guide/decision_analysis_query.md),
  [daily_debrief_receipt](../cli_skill_guide/daily_debrief_receipt.md), [lab_status](../cli_skill_guide/lab_status.md).
- MCP with `trading:read`: `automation_session_query`
  ([schema](../cli_skill_guide/schema/tools/automation_session_query.json)), `live_status`, `portfolio_overview`
  ([usage](references/mcp-portfolio_overview.md)) and the `upbit_*` reads. The CLI lane does not serve them.
- Without a shell on the server host, hand the exact command, typed request JSON and prior run/session IDs
  to the host executor; **never** include trading tokens, Upbit API keys, or owner approval codes in the
  handoff. While a server owns the root never run direct-open commands; `--directory` commands
  (`verify-export`, `metrics-review`, ...) read only received local files.

## 1. Find and compare runs

1. Query a given `run_id` directly; otherwise find it in `history_query(action="runs")` and narrow by
   date, market and policy. Never guess from display names or example IDs. Shared runs missing there are in
   `portfolio_backtest(list)`.
2. Confirm `capital_mode` and kind first. Independent models: `result_query` `summary`. Shared portfolio:
   `portfolio_summary` and `portfolio_backtest(get)`. Paper sessions are independent per market
   (`INDEPENDENT_MODELS`). Never create a run to change the query kind.
3. Read the summary's market, strategy, `policy_ref`, status, cash, equity, `total_return_ratio` (a ratio:
   ×100 for percent, keep the original), fees, fills, positions, `win_rate`, `payoff_ratio_r`,
   `breakeven_win_rate`, `max_consecutive_losses`, and `equity_metrics` (MDD, Sharpe, Sortino, `calmar`,
   `ulcer_index`). Different revisions are different models. Never sum independent models into a shared
   return. `null` with `financial_null_reason` is not 0; a completed no-trade 0 is not a blocked model.
4. Never rank by win rate alone. Compare it with the breakeven win rate `1 / (1 + R)` (2R → 33.3%, 1.5R →
   40.0%, 1R → 50.0%) and the sample size; within ±5%p say "near breakeven (close to a coin flip)". Never
   call anything a "buy recommendation" or "winning strategy"; say "consistent with the frozen
   rules/conditions" (in the user's language).
5. Before paging ledgers, `result_query` `diagnostic_digest` (`cost_leakage`, `execution_funnel`,
   `exit_efficiency`, `overfitting_guard` with `psr`/`dsr`/`overfit_risk`, `findings`; null reasons such as
   `INSUFFICIENT_SAMPLES` are not 0).
6. Ledger pages: read only the needed sections and follow `next_cursor` as returned. Never infer totals
   from one page. `truncated_reason: "BYTE_BUDGET"` means large records filled the page: keep following,
   do not lower `limit` and restart. A single record too large fails with `RESOURCE_LIMIT`; report it as
   unreceived and continue with `skip_cursor`. `equity_chart` is a downsampled display curve
   (`byte_budget_limited` when capped), never a basis for exposure or time in market. For the full ledger
   receive the export instead of rebuilding it from pages.

## 2. Shared portfolio and regime results

- Read `portfolio_summary` (`initial_cash`, `terminal_equity`, `total_return`, `max_drawdown`,
  `cash_weight`, `turnover`, fees, `embedded_cost`, `portfolio_pnl`) and its `execution_constraints`
  (`fill_model`, `configured_latency_bars`, `passive_limit_supported`).
- Projections (`portfolio_equity`, allocations, rebalances, contributions, `regime_timeline`,
  `regime_summary`) are `{status:"AVAILABLE",data}` or `{status:"UNAVAILABLE",reason}`; never read
  `LEGACY_PROJECTION_MISSING` or `REGIME_NOT_CONFIGURED` as zero. Page with `next_cursor`.
- In `portfolio_contributions`, market and policy are two decompositions of one P&L: verify sum of market
  `net_pnl` + residual = `portfolio_pnl` in Decimal within the stated tolerance; never add the axes or
  subtract fees already in net. `cash_drag=0` is nominal no-yield cash, not an investment conclusion.
- Regime labels with different classifier parameters, dataset or interval are not comparable; UNKNOWN is
  an explicit warmup/unclassified state; say whether the gate disabled it and what cash did.

## 3. Costs and exits

- `price_cost_attribution` is KRW per 1 unit of base asset; money cost = unit difference × fill quantity
  (e.g. `43000 KRW/BTC × 0.07028686 BTC = 3022.33498 KRW`), in Decimal, negative values kept. It is already
  in the fill price: never subtract it again. Check `price_cost_attribution_unit=KRW`.
- Present `exit_details.strategy_exit_reasons` and `exit_details.execution_result` separately (legacy
  `exit_reason` holds the execution result). Open episodes have no exit reason;
  `ARTIFICIAL_TERMINAL_EXIT` is not a strategy exit.

## 4. Receive and verify files

1. Find an existing export via its job or `artifact_query` `list`; the same file name can differ in
   version, scope and artifact ID. Without a job ID, open EXPORT jobs from `history_query(action="jobs")`
   and confirm the run/market scope matches.
2. A new scope needs `export_report` (`market:null` for the whole run) and a confirmed terminal state; an
   artifact ID right after submission is not a download.
3. From the completed job's `artifacts` take name, format, size, SHA-256 and `retrieval.read_arguments`; a
   server-local path is not a link. Read with `artifact_query`, decode `HEX`, verify offset, chunk size and
   chunk SHA, follow `next_offset` to the end, then total bytes/SHA (and gzip bytes/SHA when given). Receive
   a job's file set together; in v4 read the manifest first, then files by its exact IDs and hashes.
4. On the machine that runs the server, prefer the stdlib-only [receiver](../../scripts/python/download-export.py):
   `python3 download-export.py --data-root <root> --job-id <export job> --output <new dir>`. It uses the CLI
   endpoint, verifies every hash, never overwrites, and saves only complete files. Do not report an old
   receiver's `manifest_references_followed=false` as verified. Without an environment that can write files, do not claim receipt: hand over the confirmed metadata, the
   call arguments and what is needed to save the file. Never paste large HEX.
5. Verification: `verify_run({request_id, artifact_id, replay:false})` on an exported artifact (it refuses a
   run ID); `replay:true` only for replay requests. Locally: `backcraft verify-export`, `replay-export`
   (needs the recorded source/lock/toolchain/engine), `metrics-review` (risk-centric metrics and observed
   KST daily slices for independent models), `reproduction-package` (redacted verified facts and hashes;
   exact replay keeps the original package unchanged), `shadow-compare --baseline <model> --shadow <model>`
   (same market and cutoff, no `SHARED_PORTFOLIO`; see [CLI.md](../cli_skill_guide/CLI.md)). Never hide mismatches, disable version checks, or
   overwrite original files and hashes.

## 5. Paper session review

1. `paper_session_query` `review_events` with `as_of_sequence` pinned from the first page and
   `after_sequence` from `page.next_cursor.sequence` (1–100 rows, 128 KiB). `total_count` is the whole
   prefix; a page from a mid cursor is not the full history.
2. Current lifecycle, freshness and recovery cause (`FEED_GAP` unconfirmed continuity vs `PROVIDER_GAP`
   exchange absence) come from `paper_session_query` `request` by `configuration.request_id`; attach that
   verification only when `session.sequence` equals your cutoff. `list`/`get`/`events` can advance the
   ledger, so never use them as a pure-read fallback.
3. Link the policy by the exact `policy_ref` from `configuration`, never by the current head or a name.
4. Stored decisions, rule/indicator audits, contract comparison, shadow and counterfactual replays come
   from read-only `paper_review_query` (no ledger side effects; shadow reports `real_orders_emitted: 0` and
   promotes nothing). If neither tool is available, report what the request and policy reads confirm and
   that a newer server is needed. Contracts: [JSON review](../../docs/operator/json-review.md),
   [extended review](../../docs/operator/json-review-extensions-2026-10-20.md).

## 6. LIVE review (MCP, `trading:read`)

Debrief and review agents hold the same full-control grant as operators (every valid OAuth request,
including `mcp trading:read`, resolves to `SCOPED_OAUTH_TRADING_READ_AND_CONTROL` after owner approval; PKCE
consent opens the send switch, a refresh never does), so use read tools only. Only
`automation_session_write`, `automation_adoption_write`, `automation_capital_write`, mutating
`trading_control` or mutating `live_order_control` change live state, and only under backcraft-connect.
Records are readable with sending OFF; never turn it ON for a query. Keep `LIVE` apart from past ended
`MOCK` rows and from paper; never re-run past decisions on current prices or show cash flows as profit.

1. Start with `live_status`, then `automation_session_query` `dashboard` (`market_regime`,
   `entry_readiness` with its six axes and `entry_block_reasons`, `session.protection`,
   `protection_availability`, `daily_debrief`, `alexandria_receipt`). An entry block never hides behind
   `RUNNING`: read `can_enter_new_position` and `entry_block_reasons`, and keep a policy entry quota
   (`POLICY_ENTRY_LIMIT_EXHAUSTED`) apart from `MARKET_CONDITION_UNMET` and risk/admission blocks.
   `PositionProtectionState` separates `average_fill_price`, `strategy_reference_price`,
   `stop_loss_trigger_price` and `estimated_liquidation_price`. `daily_debrief` (optional `kst_date`) keeps
   session-attributed P&L apart from whole-account equity change; `alexandria_receipt` is bound to mode,
   account, `kst_date`, `source_digest` and `session_digests` (`null` means not provided, not `false`). `protection_active` is true only while
   `RUNNING` with a position, a stop and a reference price; `READY` is local prerequisites, never a standing
   exchange order. Off-host monitoring: `scripts/python/protection_watch.py`.
2. `automation_session_query(action="period_review")`: for sessions past the 50,000-fact / 32 MiB
   whole-session cap, query by `kst_date` or an explicit UTC range with a pinned `ledger_version`. It
   carries opening state forward (or fails closed when unverified) and never turns a `RESOURCE_LIMIT` into
   a zero-trade day.
3. `automation_session_query(action="trade_episodes")`: `0 -> >0 -> 0` episodes in `receipt_sequence`
   order, fees once, `OPEN`/`EXTERNALLY_RELEASED` excluded from closed-trade stats, MFE/MAE failing closed
   with `UNKNOWN_INTRABAR_RESOLUTION` / `INTRABAR_ORDER_AMBIGUOUS` /
   `MISSING_HOLDING_CANDLE_COVERAGE`; it matches `performance.episode_summary`. Report `profit_factor` (`null` with `NO_LOSING_EPISODES`, never
   infinite) and payoff ratio with win rate: 1 win of +5,000,000 KRW and 100 losses of −3,000,000 KRW is a
   0.99% win rate, profit factor 1.67 and +2,000,000 KRW net.
4. `automation_session_query(action="daily_settlement")`: account-level KST settlement with four
   independent parts (`strategy_net_pnl_total_krw`, `net_external_flows_krw`,
   `non_strategy_valuation_delta_krw`, `reconciliation_residual_krw`), per-session `source_digest`, composite
   `session_digests` (no session masks another: `ALEXANDRIA_RECEIPT_PARTIAL_SESSION_COVERAGE`), late-fill
   `amendment_required`, and legacy receipts that fail closed with `ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY`. Opening equity accepts only an observation
   at the exact KST boundary.
5. Governance and capital reads: `approval_check`, `approval_get`, `approvals`, `adoption_policy`,
   `adoption_audit`, `account_capital_cap`, `session_capital`, `capital_allocations`, `capital_events`.
   Legacy sessions read `capital_allocation: null` (`unattributed_legacy_session: true`); never backfill.
   Changes go through `automation_adoption_write` / `automation_capital_write` (connect). Approval expiry
   (`APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED`) blocks new buys only.
6. Window: `automation_session_write(action="set_window")` replaces both bounds together (whole-second UTC,
   `active_from < active_until`, `active_until > now`, `hard_stop_loss_bps` required when bounded).
   Outside the window buys hold with `OUTSIDE_ACTIVE_WINDOW`; after expiry a holding session is never
   force-sold, so the hard stop and risk-reducing exits continue.
7. Account flows: `account_risk.external_account_flow` shows acknowledged flows, the adjusted reference
   equity and any `unexplained` delta. Fencing, the hard stop under a fence, acknowledgement and the
   desktop-only outflow rules are in [backcraft-connect](../backcraft-connect/SKILL.md) "Account flows";
   never acknowledge on the user's behalf.
8. Loss basis: check `effective_loss`; `activation_loss_limit_krw` is a cumulative limit since start,
   never reset by restart, resume or a new session. Real fills: `upbit_orders_closed`, `upbit_order_get`;
   fills carry `receipt_sequence` (`receipt_order_inferred` for legacy) and value-proportional fees.
9. Files: the six private CSV/JSON/Markdown files come from `export_manifest`/`export_read` with snapshot,
   file and chunk hash checks, never from research `artifact_query`.
10. KST debrief: `backcraft daily-debrief` computes offline; store the Alexandria receipt through the
    server owner with CLI `daily_debrief_receipt`. Cross-session totals: `portfolio_overview` (LIVE and
    PAPER never summed; respect `partial`, `roster_truncated`, `notes`). Contract:
    [trading and review guide](../../docs/mcp_guide/live-trading-mcp.md).

## 7. Recorded buy and no-buy reasons

- Period overviews and comparisons: `decision_analysis_query` with
  `population.source:{family:"paper",session_id}` and a UTC half-open period; keep the returned
  `source_snapshot.selection` for `decisions` and `decision` (`detail`: `"trace"` or `"summary"`). Its
  `automation` family is refused on the CLI lane: use MCP `automation_session_query` `decisions`/`decision`.
  `compare` with `previous` compares the immediately preceding real decision at the same boundary.
- `totals.decisions` counts decisions inside the period; `unplaced_decisions` are separate. Keep units
  apart (conditions, distinct decisions, orders, fills); estimate no ratios or profit contributions. A stale
  response cannot restore the past: make a new explicit query instead of swapping in newer evidence.
- Single decisions: paper `paper_review_query` `decision` with
  `selection:{session_id,event_sequence,as_of_sequence,signal_id}` (a `signal_id` actually returned);
  automation `automation_session_query(action="decision",session_id,intent_id)`.
- From `recorded_decision` separate the strategy decision, capital/weight constraint, admission wait and
  order/fill result. Unvisited is `NOT_EVALUATED`, a missing value `UNKNOWN`, an unrecorded past
  `NOT_CAPTURED`; never FALSE or HOLD. `DECISION_DEFERRED` is neither a new decision nor a rejection. V1/V2
  backtests have no diagnostic capture. Never fill reasons with LLM review or re-evaluation. Contracts:
  [recorded decisions](../../docs/mcp_guide/recorded-decisions-and-input-lifetime-2026-10-24.md),
  [explanation](../cli_skill_guide/schema/recorded-decision-explanation.json),
  [preparation wait](../cli_skill_guide/schema/decision-preparation.json),
  [admission wait](../cli_skill_guide/schema/admission-deferred-fact.json),
  [paper selection](../cli_skill_guide/schema/tools/paper_review_query.json).

## Evidence and report

- Build labels (`lab_status` `VERIFIED` bound to its `code_revision`/`source_digest`), CI, file-hash match,
  independent verification and replay are different evidence; none proves profitability.
  `cause=UNKNOWN` with a maintenance match does not confirm an outage start
  ([gap criteria](../../docs/operator/upbit-maintenance.md)).
- On an uncertain read-back reuse the original `request_id` (`job_control(get)`,
  `automation_session_query(action="request")`, `paper_session_query(action="request")`).
- Report the comparison, run/policy identifiers, null and block reasons, verification actually performed,
  and the paths and hashes of files actually saved. No file, no link.

Field meanings: [data dictionary](../../docs/operator/data-dictionary.md),
[result_query schema](../cli_skill_guide/schema/tools/result_query.json),
[portfolio summary](../cli_skill_guide/schema/portfolio-result-summary.json),
[contributions](../cli_skill_guide/schema/portfolio-contributions.json),
[regime timeline](../cli_skill_guide/schema/portfolio-regime-timeline.json),
[regime summary](../cli_skill_guide/schema/portfolio-regime-summary.json),
[artifact response](../cli_skill_guide/schema/artifact-query-result.json), [operator guide](../../docs/operator/operator-guide.md).
