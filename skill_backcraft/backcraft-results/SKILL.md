---
name: backcraft-results
description: Query existing Sky Backcraft independent-model, shared-portfolio and regime results with costs and attribution, and receive and verify export files. Use for result comparison, file download and verification requests. Does not start new research runs or change policies or data.
---

# Backcraft result analysis and file receipt

Explain existing runs exactly. Deliver requested files only **after the client has actually received them**.
If only result analysis was requested, do not start a new backtest or policy change.

## Tools run through the CLI

- First verify live exposed tools from the connected MCP, then call `lab_status` to check `scope.private_api` and `cli_only_tools`. `paper_review_query` and `daily_debrief_receipt` in this skill and `portfolio_backtest` (`get`/`facts`/`list`) used with it are not on the public MCP list (`lab_status.cli_only_tools`). Run them with the `backcraft` CLI from a shell on the server's machine. On a connection where `cli_only_tools` is empty, call them over MCP directly. Call `result_query`, `history_query`, `paper_session_query`, `artifact_query`, `automation_session_query`, `decision_analysis_query` etc. over MCP; research/paper tools also work with `backcraft call`. The private trading reads `portfolio_overview` and `live_status` are MCP-only (`trading:read`): `backcraft call` refuses them by design.
- `backcraft tools`: one line per tool: name, `read`/`write`/`destructive`, summary.
- `backcraft tool-schema <tool> [--action <name>] [--pretty]`: input JSON Schema on one line (`--pretty` indents). E.g. `backcraft tool-schema paper_review_query --action decision`.
- `backcraft call <tool> --request <file | -> [--pretty]`: write the request JSON to a temp file and pass its path, or pass it on stdin with `--request -`. Success: one-line result JSON on stdout, exit code 0 (`--pretty` indents). Tool error: JSON on stderr (always `{"tool","code","error","hint"}`, where `code` is the JSON-RPC code for a protocol error such as a malformed request (-32602), `null` for a tool error; an argument that does not parse carries `hint.error_code:"CONTRACT_PARSE"` and `hint.offending_field`), exit code 1.
- The data root is `--data-root`, else a non-empty `BACKCRAFT_DATA_ROOT`, else `data` if a server runs there (`data/.cli-endpoint.json` exists), else the desktop app's root `~/Library/Application Support/Sky Backcraft/research` if its server runs, so the desktop app needs no flag or variable. The CLI finds the running server via `.cli-endpoint.json` in that root. With no server you get `NETWORK_UNAVAILABLE: no running backcraft server owns data root …`; tell the user. If HTTP proxy variables are set, `NO_PROXY=127.0.0.1` is required.
- If `backcraft` is not on `PATH`, the desktop app's copy is `~/Applications/Sky Backcraft.app/Contents/MacOS/backcraft`.
- Before calling a tool for the first time, read [paper_review_query](references/cli-paper_review_query.md), [daily_debrief_receipt](references/cli-daily_debrief_receipt.md), or [portfolio_backtest](../backcraft-research/references/cli-portfolio_backtest.md).
- Separate CLI-capable host agents (which run `backcraft tools`, `backcraft tool-schema`, and `backcraft call` on the server host) from remote-MCP-only agents: an agent without a shell on the server host delegates CLI-only steps to the designated host executor with the exact command, typed request JSON, and prior session/run identifiers, and asks them to paste back the result. Do not pretend to have run it or substitute another MCP tool, and **never** include trading tokens, Upbit API keys, or owner approval codes in handoff artifacts.
- When a server owns the same data root, use server-routed `backcraft call`/`tools`/`tool-schema` (note: `backcraft daily-debrief-receipt` automatically routes through `.cli-endpoint.json` / `daily_debrief_receipt` whenever a server owns the root, falling back to verified direct SQLite open only when offline). Do not run offline/maintenance commands that open the root directly while a server owns it. `--directory` commands such as `verify-export` and `metrics-review` read only received local files.

## Finding and comparing runs

- Check the current MCP tools/schemas (`backcraft tool-schema` for CLI-only tools). If a `run_id` is given, query it directly. Otherwise find it in `history_query(action="runs")`; with several candidates, narrow by date, market and policy. Do not guess from display names or past example IDs.
- First confirm the run's capital_mode and kind. Independent-model run: `result_query({action:"summary", run_id})`. Shared portfolio run: `portfolio_summary` and `portfolio_backtest(get)`. `paper_session_query` (`list`/`get`), which queries real-time paper trading (Upbit WebSocket + automatic REST backfill on disconnect), identifies per-market independent capital and fees with `capital_mode: "INDEPENDENT_MODELS"`. If a shared run is missing from the normal runs history, find it with `portfolio_backtest(list)`. Do not create a new run to change the query kind.
- Use the independent summary's `market`, `strategy`, `policy_ref`, `status`, `initial_cash`, `terminal_equity`, `total_return_ratio`, `total_fees`, `fill_count`, `closed_positions`, `open_positions`, `win_rate`, `payoff_ratio_r`, `breakeven_win_rate`, `max_consecutive_losses` and reasons. In review `equity_metrics`, besides return, MDD, Sharpe and Sortino, check the overfitting/drawdown-depth metrics `calmar` (annualized return ÷ max drawdown) and `ulcer_index` (RMS of drawdown from peak over the whole interval). Same family but different revision/model are separate. Do not sum independent models' terminal equity and report it as a shared-portfolio return. For a shared run, read the result of its one actual cash pool.
- `total_return_ratio` is a ratio. For percent, multiply by 100 and preserve the original JSON value and unit. Do not turn `null` and `financial_null_reason` into 0/no loss. Conversely, distinguish the 0 return of a model that actually completed with no trades from a blocked model.
- Do not rank by win rate alone. Compare it against the **breakeven win rate `1 / (1 + R)`** for payoff ratio `R` (average win ÷ average loss, or target/stop ratio) (e.g. `2R` → `33.3%`, `1.5R` → `40.0%`, `1R` → `50.0%`) and the sample size (`closed_positions`). If the observed win rate is within `±5%p` of breakeven, state `"near breakeven (close to a coin flip)"`. Never package any market, policy or signal as a `"buy recommendation"` or `"winning strategy"`; always describe it as `"consistent with the frozen rules/conditions"`. Write these labels in the user's language.
- Use `result_query(action="costs", run_id, model_id)` or `action="ledger"` only when detail is needed. To diagnose strategy bottlenecks and overfitting risk at once, call `result_query({action:"diagnostic_digest", run_id, model_id?, trial_count?})` before paging through the whole ledger and read `cost_leakage` (explicit fees, embedded price-cost drag, cost-free hypothetical return), `execution_funnel` (`VolumeCap`, `PassiveNotPenetrated`, capital/rule block bottlenecks), `exit_efficiency` (MFE capture, share of `profit_giveback_episodes` that closed at a loss after an intraday profit), `overfitting_guard` (`psr`, `dsr`, `overfit_risk`) and `findings` (do not turn null reasons such as `INSUFFICIENT_SAMPLES` into 0). Put ledger arguments inside `query`:

```text
{action:"ledger", query:{run_id, model_id, section:"episodes", range:null, cursor:null, limit:100}}
```

Read only the needed sections among `signals`, `orders`, `order_events`, `fills`, `episodes`, `equity`,
and continue with the returned cursor as-is. Do not infer the total count from one page or truncated output.
A page can hold fewer than `limit` records: `truncated_reason: "BYTE_BUDGET"` means large records (for
example signals with policy traces) filled the response size cap, and `next_cursor` resumes at the first
record left out. Keep following it; do not lower `limit` and restart.
If one record cannot fit on its own the call fails with `RESOURCE_LIMIT`; its structured hint names the
record (`record.offset`, `record.context`, `record.encoded_bytes`) and `skip_cursor` resumes after it.
Report that record as unreceived, then continue with `skip_cursor`.
For a display summary curve use `result_query({action:"equity_chart", run_id, model_id, max_points:256})`
(`max_points` 4–4096; the server returns exactly `min(total_count, max_points)` marks and always keeps the first
and last. The response is capped at 352 KiB and a mark is roughly 0.9 KB, so about 400 marks fit: above that the
server returns as many as fit, preserving extremes, and sets `byte_budget_limited: true`. A sampled chart is not spread evenly in time, so never derive exposure or time in
market from it; page the `equity` ledger section instead.)
If the full ledger is needed, receive the export file instead of rebuilding it from pages.

## Shared portfolio and regime results

- Summary: read `initial_cash`/`terminal_equity`/`total_return`/`max_drawdown`/`cash_weight`/`turnover`/`fees`/`embedded_cost`/`portfolio_pnl` and `execution_constraints` (`fill_model`, `configured_latency_bars`, `passive_limit_supported`) from `result_query({action:"portfolio_summary",run_id})`. Preserve the original unit when showing ratios.
- For equity/allocations/rebalances and regime_timeline, query only the needed action in the form `{action:"portfolio_equity",run_id,limit:100}`. Send `data.next_cursor` back as `cursor`; distinguish total_count from returned rows. The current projection page cap is 500, unlike the normal model-ledger limit.
- Every portfolio/regime projection is `{status:"AVAILABLE",data:...}` or `{status:"UNAVAILABLE",reason:...}`. Do not turn LEGACY_PROJECTION_MISSING or REGIME_NOT_CONFIGURED into a 0 return or empty success. Existing facts can be checked with `portfolio_backtest(action="facts",run_id,kind,offset,limit)`.
- In `portfolio_contributions`, market and policy are two decomposition axes of the same economic PnL. Verify **sum of market net_pnl + residual = portfolio_pnl** in Decimal within the response's tolerance (currently 0.00000001). Do not add the two axes together, and do not subtract fees/embedded_cost already included in net again.
- cash_drag=0 is nominal no-yield cash accounting. Do not read it as an investment conclusion that there is no unobserved opportunity cost, or as a cash loss against a benchmark. MDD is based on observed equity marks.
- Read per-label time/PnL/MDD/trades/turnover/cost/transitions from `regime_summary`, and per-market previous/current/time/reason/feature reference from `regime_timeline`. UNKNOWN is an explicit warmup/unclassified state. Check whether the user gate is DISABLED and explain the cash behavior. Do not treat results with different classifier parameters/dataset/interval as equivalent because label names match.
- Do not confuse shared results with old-version model exports. Confirm that an export for the requested run kind is actually provided; if not, deliver the supported public projection and do not report having received the full ledger file.

## Interpreting costs and exits

- The existing `price_cost_attribution` of a ledger fill is a difference **per 1 unit of base asset, in KRW**. Read it together with the latest MCP fill's `price_difference_per_unit`, `price_cost_attribution_unit`, `embedded_price_cost_quote`.
- Actual money cost = unit price difference × fill quantity. E.g. `43000 KRW/BTC × 0.07028686 BTC = 3022.33498 KRW`. Verify in Decimal, not float. Do not clamp the negative value of a favorable fill to 0.
- Check the latest costs response's `price_cost_attribution_unit=KRW` and the review's cost schema/unit. This price cost is already in the fill price; do not subtract it again from cash/PnL. Do not mistake an old review's unit-price sum for the latest KRW aggregate.
- The episode's existing `exit_reason` is a legacy field name holding the execution result. Present the latest response's `exit_details.strategy_exit_reasons` and `exit_details.execution_result` separately. Do not rewrite original signal reasons into free-form natural-language strategy conditions.
- Open episodes have no exit reason. Do not count the forced terminal liquidation `ARTIFICIAL_TERMINAL_EXIT` as a strategy-triggered exit.

## Receiving full files

1. If the wanted export already exists, find its metadata via that export job or `artifact_query({action:"list",run_id})`. The same file name can differ in export version, scope and artifact ID; do not mix them. Without an export job ID, open EXPORT candidates from `history_query(action="jobs")` with `job_control(get)` and confirm the requested run/market scope and `artifacts[].run_id` match. Do not pick the target by job-list name or time alone.
2. If the requested scope needs a new export, submit `export_report` with request_id/run_id and the scope (whole run: `market:null`; one market: that market) and confirm a terminal state with `job_control(get)`. Receiving an artifact ID right after submission is not download completion.
3. From the completion response's top-level `artifacts`, get file name, format, size, SHA-256 and `retrieval.tool_name/read_arguments`. A server-local path is not a download link.
4. If the repository and a runnable client exist, reuse the existing receiver. Run the command below **from the repository root**; replace the URL with the current connection's real URL and the output with a new client directory:

```sh
python3 scripts/python/download-export.py \
  --mcp-url "$BACKCRAFT_MCP_URL" \
  --job-id "$BACKCRAFT_EXPORT_JOB_ID" \
  --output "$BACKCRAFT_RECEIVE_DIR"
```

Do not pin the address to a past Quick Tunnel value. The receiver uses only the standard library
and does not overwrite existing files. Receive a completed export job's file set together to keep
the manifest's correspondence with review/ledger. In v4, receive only the manifest first via the job,
then read the remaining files by the manifest's exact IDs and hashes. Do not report an old receiver's
`manifest_references_followed=false` warning as successful manifest-reference verification.
If corrected references are needed, use a new export that preserves the original.

Without the receiver, call `artifact_query` with `retrieval.read_arguments`.
Decode `HEX` to bytes, verify offset, chunk size and chunk SHA, and follow `next_offset`
to the end. Finally check total bytes/SHA and, where provided, gzip-decompressed bytes/SHA.
Do not paste large HEX into replies. Without an environment that can write files, do not claim receipt
is complete; clearly hand over the confirmed metadata, the call arguments and the environment needed to save the file.

## Automated and live trading review

### Manual JSON review of paper

- When the current tool schema has `review_events`, start with
  `paper_session_query({action:"review_events",session_id,after_sequence:null,as_of_sequence:null,limit:50})`.
  Pin the returned `as_of_sequence` and send `page.next_cursor.sequence` as
  `after_sequence` to read the next page. Limits: 1–100 rows and 128 KiB of original event
  JSON. On RESOURCE_LIMIT reduce limit; if a single row still exceeds it, leave it unreceived.
- `page.total_count` is the whole prefix up to the cutoff; `returned_count` is this page.
  Do not report a last page that started from a mid cursor as the full history.
  Do not merge markets/models/decisions by time axis alone; keep the original outcome/reasons/state/target.
- `configuration` is the original run configuration. Link `policy_query(get)` by policy_ref's exact
  ID/revision/digest; do not infer the policy from the current head or coin/strategy name.
  Preserve the original AST's AND/OR/NOT, rule order, Decimal/f64 and units.
- Read current lifecycle, freshness, recovery cause (`FEED_GAP` unconfirmed/broken continuity vs `PROVIDER_GAP` exchange absence evidence), and limited accounting verification with
  `paper_session_query({action:"request",request_id:configuration.request_id})`.
  Check found/session_id/policy_ref, and attach that current verification result to the prefix only when
  `session.sequence` equals the cutoff. Otherwise keep the verification scopes separate.
- Existing `list/get/events` can advance the ledger through polling/reconciliation.
  Do not call them as a fallback for a pure review request. Review saved decisions with the read-only
  `paper_review_query` (`decision`/`audit_rules`/`audit_indicators`/`compare_contract`/`shadow`/`counterfactual`),
  without ledger side effects. Session list, detail, events and request receipts belong to `paper_session_query`, not this tool.
  If `paper_review_query` is not on the MCP list, call it with `backcraft call paper_review_query`.
  If neither `review_events` nor `paper_review_query` is usable,
  report what the existing Request and policy queries confirm and that a new server/schema deployment is needed.
- `paper_review_query({action:"shadow", request:{session_id, market, expected_session_sequence, expected_baseline_policy_ref, candidate_policy_ref, cutoff}})` pins a non-zero sequence and a finalized `cutoff` of a verified (`PASS`) running PAPER session, re-runs `candidate_policy_ref` up to the same `cutoff` in an isolated in-memory virtual account, and returns `baseline`/`candidate` summaries, difference aggregates (`decision_disagreements`/`risk_disagreements`/`execution_disagreements`/fee, price-cost and equity deltas) and up to 100 `decision_differences`. It reports `real_orders_emitted: 0`, `promotion_applied: false` and neither promotes a policy nor sends orders. For offline comparison of independent paper models within the same run, use CLI `backcraft shadow-compare --directory <received-dir> --baseline <model-id> --shadow <model-id>` (same market and same decision cutoff/source bar required, `SHARED_PORTFOLIO` not allowed, `real_orders_emitted: 0`).
- Without a saved per-condition evaluation trace, the result is UNKNOWN/NOT_CAPTURED; do not infer FALSE or
  NOT_EVALUATED. Label after-the-fact value comparisons as reconstruction from the saved
  snapshot. Do not extend an accounting/event/reference PASS into verification of strategy, indicators, provider first-seen or profitability.
  Without candidate dedup rules/comparison results, opportunity counts and hypothetical PnL are not provided.

For related contracts and separated examples use [read-only JSON review](../../docs/json-review.md) and [extended JSON review contract](../../docs/json-review-extensions-2026-10-20.md).

Distinguish research runs from the `session_id`s of real-time paper trading (CLI/Desktop `paper_session_write` / `paper_review_query`) and live automated trading (`automation_session_write`, `LIVE` only).
External Evidence registration via MCP is retired and unavailable. **Never start `MOCK` mode in `automation_session_write`** (real-time paper trading must use `paper_session_write`; `automation_session_write` is for live-account `LIVE` only).
On the production trading server every owner-approved connection holds full control (any valid `scope`, including `mcp trading:read`, yields `SCOPED_OAUTH_TRADING_READ_AND_CONTROL`) and its consent opens the shared managed live-order send switch, so debrief and review agents get no separate read-only grant: use read tools only, and do not mutate unless the operator asked. Only `automation_session_write`, `automation_adoption_write`, `automation_capital_write`, mutating `trading_control`, or mutating `live_order_control` change live state. On uncertain mutation outcomes, reuse the original `request_id` and perform durable readback (`automation_session_query(action="request")`, `paper_session_query(action="request")`, or `job_control(get)`).
With private `trading:read`, read the saved candles, indicators, reasons, governance approvals, capital allocations, and ledger of the time via `automation_session_query` `decisions`/`decision`/`performance`/`trade_episodes`/`dashboard`/`daily_settlement`/`period_review`/`approval_check`/`approval_get`/`approvals`/`adoption_policy`/`adoption_audit`/`account_capital_cap`/`session_capital`/`capital_allocations`/`capital_events`. Preserve `LIVE` (and, when querying past finished `MOCK` history left in SQLite, that mode), the frozen policy version, cost/valuation basis and null reasons; do not confuse past `MOCK` history with live trading performance. Do not re-run past decisions on current prices or show cash flows as profit.

- **`automation_session_query(action="period_review")`** (for long-running sessions exceeding the 50,000-fact / 32 MiB whole-session `performance`/`export_manifest` cap):
  - Query a bounded window by canonical `kst_date` (`YYYY-MM-DD`) XOR an explicit UTC half-open range `[period_start_utc, period_end_utc)`, with optional pinned `ledger_version` and bounded pagination.
  - Carries forward verified opening quantity, cost, and cumulative fees from prior history (failing closed with an explicit unavailable reason rather than guessing `0` if opening evidence is unverified), separates decision time / exchange fill time / local receipt time, keeps pinned pages unmodified when late fills arrive while surfacing a newer correction version, and distinguishes actual zero-trade periods from insufficient evidence or query errors (never turning a 50k-fact / 32 MiB `RESOURCE_LIMIT` into a zero-trade day).
- **`automation_session_query(action="trade_episodes")`** (individual strategy trade journal & performance statistics):
  - Groups fills in deterministic `receipt_sequence` execution order into `0 -> >0 -> 0` episodes (`CLOSED`, `OPEN`, `EXTERNALLY_RELEASED`), combining split buys/sells into one episode and deducting fees exactly once.
  - Excludes `OPEN` and `EXTERNALLY_RELEASED` episodes from closed-trade win rate, payoff ratio, and expectancy; computes causal holding-period MFE/MAE from persisted candles and fails closed with `UNKNOWN_INTRABAR_RESOLUTION` / `INTRABAR_ORDER_AMBIGUOUS` / `MISSING_HOLDING_CANDLE_COVERAGE` when candle resolution cannot prove intrabar order. Matches `performance.episode_summary` and discloses the return denominator and capital-flow adjustment basis explicitly.
  - The summary also gives `winning_net_total_krw`, `losing_net_abs_total_krw` and `profit_factor` (gross profit ÷ gross loss; `null` with `NO_LOSING_EPISODES` when nothing lost, never infinite or zero). Payoff ratio = average win ÷ average loss. Never judge by win count or win rate alone: 1 win of +5,000,000 KRW and 100 losses totalling −3,000,000 KRW is win rate 0.99%, profit factor 1.67, payoff ratio 166.67, and +2,000,000 KRW net.
- **`portfolio_overview`** (MCP `trading:read` or desktop; `backcraft call` refuses it by design): LIVE and PAPER books side by side, never summed — session counts, realized/unrealized/total P&L, and closed-trade statistics net of fees (wins/losses/breakeven, win rate, gross profit/loss, profit factor, payoff ratio, expectancy) folded from raw totals across sessions, never averaged per session. Respect `partial`, `roster_truncated` and `notes`. See [portfolio_overview](references/mcp-portfolio_overview.md).
- **`automation_session_query(action="daily_settlement")`** (account-level composite KST `[00:00, next 00:00)` settlement):
  - Decomposes `account_equity_change_krw` into four independently computed parts (`strategy_net_pnl_total_krw`, `net_external_flows_krw`, `non_strategy_valuation_delta_krw`, `reconciliation_residual_krw`) and lists each session's own attributed `PnL`/fees/`source_digest` without copying whole-account equity changes onto individual sessions.
  - Binds multi-session Alexandria receipts via canonical ascending `session_digests` covering every session for `(mode, account_identity, kst_date)` so one session's receipt never masks another (`ALEXANDRIA_RECEIPT_PARTIAL_SESSION_COVERAGE`), flags late-fill revisions via `amendment_required` / `supersedes_source_digest`, and preserves legacy pre-migration-0031 receipts untouched (failing closed with `ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY` when a saved receipt matches only `PRE_V31_FILL_ORDER`).
- **Strategy adoption approvals (`approval_check`/`approval_get`/`approvals`/`adoption_policy`/`adoption_audit`) and capital allocation ledger (`account_capital_cap`/`session_capital`/`capital_allocations`/`capital_events`)**:
  - Read-only `trading:read` inspection verifies whether a session matches its frozen approval (`criteria_frozen_at_utc <= evaluation_completed_at_utc`, zero field tampering, validity window, and risk ceilings including optional `risk.max_spread_bps`, `risk.max_estimated_slippage_bps`, `risk.max_orderbook_age_seconds`, and `risk.block_warning_market_entries`) and inspects the 5-bucket capital segregation (`UserHeld` manual holdings, external flows, unresolved orders, held funds, and strategy unreserved cash). Legacy/unbound sessions return `capital_allocation: null` (`unattributed_legacy_session: true`) — never guess or backfill historical capital attribution.
  - Mutations (`automation_adoption_write`, `automation_capital_write`) require `trading:control` (relaxing `ENFORCE_LIVE_APPROVAL` to `OBSERVE_LEGACY` is Desktop-only). Mid-run approval expiry (`APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED`) blocks new buys while permitting healthy risk-reducing exits without auto-pausing/auto-liquidating and without bypassing `LiveOrderControl` send OFF, emergency stop, or reconciliation fences (the only order admitted outside `RUNNING` is the hard stop under `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION` or a plain pause, which sells the session's own coins only).
- **Active window (`set_window`) inspection**: `automation_session_write(action="set_window")` replaces both `active_from` and `active_until` together (omitted/`null` clears that bound; requires whole-second UTC `:SSZ` timestamps, `active_from < active_until`, `active_until > now`, and `risk.hard_stop_loss_bps` whenever either bound is non-null). Outside `[active_from, active_until)` decision candles hold with `OUTSIDE_ACTIVE_WINDOW` while hard stop-loss protection still runs; post-expiry (`now >= active_until`) flat sessions stop cleanly while holding sessions remain `RUNNING` (never force-sold) so hard stop-loss and risk-reducing exits continue protecting the position.

- `automation_session_query({action:"dashboard", session_id, kst_date?})` returns these separately:
  - `market_regime`: judges the operating regime (`Ready`/`Stale`/`InsufficientHistory`/`DataGap`/`Unavailable`) from the **latest 33 consecutive finalized decision bars** of the selected market/interval.
  - `entry_readiness`: separates 6 independent axes (`execution_state`, `data_ready`, `trading_control_active`, `transmission_permitted`, `order_capable`, `active_holding_risk_krw`) from `can_enter_new_position` and `entry_block_reasons` (an entry block does not hide behind a `RUNNING`/`READY` state). If the policy declared the `ENTRY_QUOTA` label on a `used < limit` condition, the integer limit (`cumulative_entries_used`/`cumulative_entry_limit`) and `POLICY_ENTRY_LIMIT_EXHAUSTED` are distinguished from `MARKET_CONDITION_UNMET` and risk/admission/reconciliation blocks.
  - `session.protection` (`PositionProtectionState`), `protection_availability` (`AutomationProtectionAvailability`), and `automation_session_write`: the `LIVE`-only `start` requires `risk.hard_stop_loss_bps` (1~10,000 bps) for a hard stop, together with the orderbook guard `risk.max_orderbook_age_seconds`, `risk.max_spread_bps` and `risk.max_estimated_slippage_bps` (owner-approved 5 s / 30 bps / 30 bps, never filled in by the server); an entry the bid side could not exit within those bounds is refused (`EXIT_ESTIMATE_*`). A session whose frozen risk lacks any of these fields is exit-only (`LIVE_ENTRY_EXIT_GUARANTEE_MISSING` on every `BUY` at admission and send claim; sells and the stop still run). `PositionProtectionState` separates `average_fill_price`, `strategy_reference_price`, `stop_loss_trigger_price` (`strategy_reference_price * (1 - hard_stop_loss_bps / 10,000)`) and `estimated_liquidation_price`, and is `protection_active: true` **only when the session is `RUNNING`, `actual_qty > 0`, `hard_stop_loss_bps > 0` and `strategy_reference_price > 0` all hold** (a paused or flow-fenced `LIVE` session whose hard stop is still judged reads `false`, and `protection_availability` reads `BLOCKED` with `SESSION_NOT_RUNNING`). `protection_availability` reports `status` (`READY`/`NO_POSITION`/`BLOCKED`/`UNKNOWN`), `strategy_quantity`, `hard_stop_configured`, and `blockers[]` (`READY` means local stop-loss prerequisites are satisfied, never a standing exchange order or fill guarantee; monitor externally with `scripts/python/protection_watch.py` on an independent host to catch power-off/sleep/isolation via `HEARTBEAT_EXPIRED`). Persisted fills carry monotonic `receipt_sequence` (legacy inferred order flagged via `receipt_order_inferred`) and value-proportional fee allocation. The `stop` response's `stop_report` distinguishes strategy holdings (`StrategyAcquired`) from the user's pre-existing holdings that automation does not touch (`UserHeld`).
  - `daily_debrief` (optional `kst_date` `YYYY-MM-DD` reviews a past day; includes `late_received_fill_count` for fills received late after close): separates session-attributed PnL (`intraday_realized_pnl_krw`/`intraday_net_pnl_krw`/`cumulative_session_net_pnl_krw`) from whole-account equity change (`opening_equity_krw`/`observed_equity_krw`/`account_equity_change_krw`/`balance_reconciliation_delta_krw`). Opening equity (`opening_equity_krw`) accepts **only observations at the exact KST day boundary (`00:00:00 KST` = previous day `15:00:00Z`)**.
  - `alexandria_receipt` / `latest_alexandria_receipt`: bound to the local debrief's `mode`, `account_identity`, `kst_date`, `logical_key` (`backcraft/daily-debrief/{account_identity}/{kst_date}`), `source_digest` (`source_digest_version`), and composite `session_digests`; show the remote byte hash `note_content_hash`, any late-fill `amendment_required` / `supersedes_source_digest` state, any `ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY` notice, and the independent source/index/verification flags separately (`null` means not provided, not `false`).
- External flows on a `LIVE` account: a KRW deposit or withdrawal, or a coin bought, sold or moved outside the app, that the ledger cannot explain moves every `RUNNING` `LIVE` session on the account, and every `PAUSED` one without a recovery reason, to `NEEDS_RECONCILIATION` (recovery reason `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`; error and loss reason `LIVE_ACCOUNT_FLOW_UNRECONCILED`); a session already held or paused for another reason keeps it. With no `RUNNING`, `PAUSED` or `NEEDS_RECONCILIATION` `LIVE` session on the account the divergent read is only recorded (no fence; admission and the send claim still refuse on the ledger), and the acknowledgement can be made through a `STOPPED` `LIVE` session, which stays `STOPPED`. The hard stop keeps running under that fence, while `PAUSED` with that reason, and while `PAUSED` with no recovery reason (an explicit Pause keeps it; to place no orders use stop, the emergency latch or the send switch): a market sell of the session's own coins only (`PROTECTIVE_EXIT_UNDER_FENCE`), refused under the emergency latch, send OFF, an inactive grant, unresolved own orders, a coin shortfall or a stale balance/feed (a stale current mark no longer refuses it). Any other recovery reason (order readback, restart, a candle gap), `STOPPED`, `FAULTED` and `BLOCKED_APPROVAL` have no stop. A pure KRW deposit is acknowledged automatically by the server on the next comparable read (source `SYSTEM_AUTO_KRW_INFLOW`, no pause, loss reference moved by the deposit; shown as `external_account_flow.last_auto_acknowledgement {amount_krw, observed_at_utc}`) when there is no coin delta or outflow, nothing is locked, no open/reserved orders, no emergency latch, the activation reference is VERIFIED, no session is held or paused for another recovery reason, and the read is comparable, whatever capital allocations the sessions have (a `LIVE` session without a bound allocation never buys: `CAPITAL_ALLOCATION_REQUIRED`; it may sell only its own coins, `MANUAL_HOLDING_PROTECTED` beyond them; an allocated session sizes its orders and held weight on the smaller of account equity and its allocation, so a deposit neither buys more nor trims); a manual acknowledge afterwards returns `NO_KRW_DIFFERENCE`. An automatic acknowledgement advances `sequence` on every active `LIVE` session of the account, so a Pause or Stop prepared before it conflicts once; read again and retry. Every other flow fences and needs the operator, including a deposit first seen in a day-rollover read, in a read judged only because it is overdue, or while any currency has a locked balance (for example the owner's resting manual order). A new `LIVE` session never takes over a stopped session's coins: a start is refused with `LIVE_MARKET_HELD_BY_STOPPED_SESSION` while a `STOPPED`, `FAULTED` or `BLOCKED_APPROVAL` `LIVE` session of the same account and market still holds them, until they are sold on Upbit or that session's position record is released on the desktop. `account_risk.external_account_flow` shows the net `acknowledged_flow_krw`, its parts `acknowledged_deposits_krw` and `acknowledged_withdrawals_krw` (both positive magnitudes), `adjusted_reference_equity_krw` (activation reference equity plus acknowledged flows, which is what the activation loss limit is measured against) and, while the latest read does not reconcile, `unexplained` (`delta_krw`, `asset_deltas`, `differing_currencies`, `acknowledgeable`, `blocked_reasons`). Only the operator may explain it, with `automation_session_write` `acknowledge_account_flow` (`trading:control`; not on the CLI lane). Inflows (a KRW deposit, coins that arrived) may be acknowledged over OAuth; any outflow (a withdrawal, coins sold or sent out) lowers the loss reference and is acknowledged only from the desktop app. Pass the shown `delta_krw` as `expected_delta_krw` (it is `0` when only coins differ), every shown `asset_deltas` entry in `expected_asset_deltas`, and `confirmation: "ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW"`. The backend re-reads the account and refuses a mismatch, an unnamed coin difference, a coin shortfall a session still claims (`NON_KRW_POSITION_SHORTFALL`), open or reserved orders, the emergency latch, or a missing/unverified activation reference. On a manual acknowledgement every `RUNNING` or flow-fenced `LIVE` session on the account becomes `PAUSED` with no reason, never `RUNNING` (a session held for another reason keeps it); a reconciling read settles fenced sessions the same way. Resume them explicitly. The response's `account_flow_acknowledgement.affected_sessions` lists each settled session (`session_id`, `previous_state`, `state`, `holds_position`); a paused session keeps only its hard stop and makes no strategy decision, so resume them (or close the position) right after acknowledging. Never acknowledge a flow on the user's behalf. Operator acts that are desktop-only and never served over MCP or the CLI: acknowledging an outflow, clearing the emergency stop, and releasing a STOPPED `LIVE` session's claim on coins sold by hand (the released quantity is no longer managed and the app will never sell it; the review shows it as `POSITION_RELEASED_UNPRICED`).
- KST daily debrief/receipt CLI: `backcraft daily-debrief --request <json-or-toml>` settles the input KST-boundary balances and fill times and derives a fixed `idempotency_key` (no external writes). To store an Alexandria readback receipt bound to `(mode, account_identity, kst_date, source_digest, session_digests)` through the running server owner, run `backcraft call daily_debrief_receipt --request <file>` (see [daily_debrief_receipt](references/cli-daily_debrief_receipt.md)) or `backcraft daily-debrief-receipt --request <json-or-toml> [--data-root data]`, which automatically routes via `.cli-endpoint.json` when a server owns the root and falls back to verified direct SQLite open only when offline.

Receive the 6 CSV/JSON/Markdown files with export_manifest/export_read
and verify snapshot, file and chunk hashes and total length. Research artifact_query does not
have these private files. Follow the [trading and review contract](../../docs/live-trading-mcp.md).

A review or download request is not a live_order_control enable or approval to start trading.
Records are readable with transmission OFF. Do not turn it ON for a plain result query.

## Verification, history, reporting

- Submit an independent verification request as `verify_run({request_id,artifact_id,replay:false})` and check the completed report's status/findings. Use `replay:true` only for replay requests. Use an artifact ID actually returned for that package. `verify_run` refuses a run ID: export the run first and pass the exported artifact's ID.
- Verify local files with `backcraft verify-export --directory <received-dir>`. `replay-export` must meet the recorded source/lock/toolchain/engine conditions. Do not hide mismatches or disable version checks. Distinguish replay on the original source from independent verification on the current source.
- For extra projections from a verified local export, use the read-only CLIs:
  - `backcraft metrics-review --directory <received-dir>`: for independent models (excluding `SHARED_PORTFOLIO`) produces `ResultInterpretationContext`, risk-centric metrics (`RiskCentricPerformanceSummary`: payoff ratio, trade expectancy, drawdown recovery time, repeated re-entry losses, top-profit concentration, MFE/MAE gap, `cash_hold_loss_avoidance_counted_as_profit: false`) and observation-based KST daily slices (`kst_daily_slices` — observed mark endpoints, not midnight-boundary balances).
  - `backcraft reproduction-package --directory <received-dir>`: outputs redacted JSON (`spot-lab-reproduction-evidence-v2`) holding only verified economic facts and `original_artifact_sha256`, `replay_inputs` and dataset/policy/decision hashes. Exact replay requires keeping the original `replay-export` package unchanged.
- Preserve existing file, ledger and run hashes. Do not fix old numbers by overwriting original files. In comparison reports, state unit/schema and the meaning before and after the change.
- `cause=UNKNOWN` with `OFFICIAL_COMPLETED_MAINTENANCE_MATCH` does not confirm the actual outage start. Show the evidence with its uncertainty; do not interpolate bars or lift blocks.
- `lab_status` implementation labels, a source-bound verification_receipt, CI success, file-hash match, independent verification and replay success are different evidence. VERIFIED is build verification bound to the current response's code_revision/source/lock/schema/engine/toolchain, not evidence of profitability or consumer E2E. Distinguish IMPLEMENTED_UNVERIFIED without a receipt from an absent feature. Report as success only the steps actually confirmed.

The final answer gives, as needed, the comparison summary, run/policy revision identifiers, null/block reasons,
verification performed, and links and hashes of files actually saved. If there is no file, do not invent a link.

## Buy and no-buy reasons recorded by the engine

Use `decision_analysis_query` for period overviews and individual decision comparison when the current tool list
provides it. In `overview` `population`, name the source session as
`source:{family:"paper"|"automation",session_id}` and give a UTC half-open
`period:{start,end}` plus the needed saved policy and market. Keep the returned
`source_snapshot.selection` as-is to read the `decisions` list and the `decision`
source evidence (`decision` supports an optional `detail`: `"trace"` (default) includes the full `condition_trace` rows, `"summary"` omits raw condition rows and keeps only `unified_rationale`, `condition_trace_capture` and action/reasons). Lists use `page:{offset,limit}` and optional filters for stage, original reason,
strategy/post-constraint action and execution state. `compare` with
`against:{kind:"previous"}` compares the immediately preceding actual decision at the same session/market/evidence boundary,
not the previous row left after filtering. If that record predates the selected period,
keep the separate comparison window of `compared_source_snapshot` and do not add it to period totals. Explicit comparison
uses `against:{kind:"selected",selection,decision_id}`, keeping each selection's evidence boundary.

`totals.decisions` counts records whose decision time falls in the selected period.
`unplaced_decisions` and the list's `unplaced_count` are separate records whose period membership cannot
be determined; do not add them to period totals. Keep the units apart: condition occurrences, per-reason
distinct_decisions, order and fill counts. Do not estimate ratios or profit contribution.
Paper uses the event prefix; automation uses the digest of the current, unchanged
saved snapshot. An automation stale response means the past cannot be restored;
do not silently swap in the latest evidence; create a new query with an explicit refresh.
Do not turn a query-limit overflow into truncated period statistics. Automation queries need the existing
trading-read permission; do not turn on gates or resume strategies for this analysis.
If the tool is not available yet, state separately what existing single-item queries provide and that deployment is needed.

Check the actual tool schema and saved responses first. For paper, put
`selection:{session_id,event_sequence,as_of_sequence,signal_id}` into `paper_review_query`
`decision`, pinning the selected original signal ID and the inclusive cutoff. Use only a `signal_id` actually
returned in that event; with several signals, choose one explicitly.
For automation use `automation_session_query(action="decision",session_id,intent_id)`.

From `recorded_decision`'s actual weight, raw and post-constraint target weight, per-condition operand/operator and
evaluation results, distinguish strategy decision, capital/weight constraint, admission wait and order/fill result.
An unvisited condition is NOT_EVALUATED, a missing required value is UNKNOWN, a past non-record is
NOT_CAPTURED. Do not turn a missing record into FALSE or HOLD. Later fills reflect
only exactly linked facts within the selected cutoff. DECISION_DEFERRED from preparation wait or admission wait
does not mean a new decision, a rejection or a known exchange fill.

V1/V2 backtests keep the existing model-ledger serialization and have no new diagnostic capture.
Distinguish new records of V3, paper and automation from past omissions. Buy reasons explain only facts the engine
left at the original evaluation; do not fill them with LLM review or re-evaluation or extend them into
proof of profitability. If the server is an old version, state that the fields are not provided and deployment is needed.

Contracts: [decision and input protection](../../docs/recorded-decisions-and-input-lifetime-2026-10-24.md),
[decision explanation schema](../../docs/schema/recorded-decision-explanation.json),
[preparation wait schema](../../docs/schema/decision-preparation.json),
[admission wait schema](../../docs/schema/admission-deferred-fact.json),
[paper selection schema](../../docs/schema/paper-review-query.json).

## Read only what you need

Outside the repository, check the actual MCP schema (`backcraft tool-schema` for CLI-only tools) instead of relative paths.

- Field meaning: [data dictionary](../../docs/data-dictionary.md), [result-query schema](../../docs/schema/mcp-result-query.json).
- Shared accounting: [summary](../../docs/schema/portfolio-result-summary.json), [contributions](../../docs/schema/portfolio-contributions.json), [regime timeline](../../docs/schema/portfolio-regime-timeline.json), [regime summary](../../docs/schema/portfolio-regime-summary.json).
- Receipt and jobs: [operator guide](../../docs/operator-guide.md), [receiver](../../scripts/python/download-export.py), [artifact response schema](../../docs/schema/artifact-query-result.json).
- Maintenance evidence: [gap classification criteria](../../docs/upbit-maintenance.md).
- Connection, OAuth scopes, CLI routing, and LIVE governance: [backcraft-connect](../backcraft-connect/SKILL.md).
