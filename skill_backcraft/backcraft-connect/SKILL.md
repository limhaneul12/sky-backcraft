---
name: backcraft-connect
description: Check the Sky Backcraft plugin's MCP connection, OAuth scopes, CLI-only tool routing, realtime readiness, and LIVE protection/governance capabilities. Use for connection errors, authentication, CLI vs MCP dispatch, and telling paper from live trading.
---

# Sky Backcraft connection, OAuth & governance check

Query the installed plugin's actual live MCP tools and schemas first, then read `lab_status`
(`scope.private_api`, `cli_only_tools`, build identity `code_revision`/`source_digest`, and limits).
OAuth login uses the host's connection screen. **Never** enter, store, or include API keys,
trading tokens, owner approval codes, or auth files in chat, plugin files, or handoff artifacts.
Report an auth failure as an auth failure; do not bypass it by disabling auth or switching to a
public/desktop endpoint.

## Tool envelope (version 1.0)

`lab_status.tool_envelope_version` names the envelope this server speaks. Under `"1.0"` every list answer and error has one shape:

- A list answer holds `items`, `returned_count`, `total_count` (`null` when the tool does not count) and `next_cursor`. A page may sit under a wrapper key (`page`, `data`). Send `next_cursor` back unchanged as `cursor`; `null` means the last page. `limit` is optional (default 50).
- The older inputs (`offset`, `after_sequence`, `after_session_id`, `after_policy_id`, `before_revision_number`) and the older fields `next_offset` / `next_sequence` still work but are deprecated. A request with both `cursor` and its older input is refused.
- Before 1.0 the list was `records` (result ledger, research suite, collection schedule, storage maintenance), `dataset_ids` / `observations` (`dataset_query`), `artifacts` (`artifact_query list`) or a bare array (`portfolio_backtest facts` / `list`). All are `items` now.
- Exceptions: `automation_session_query ledger` answers `orders` and `fills`; byte-range reads (`artifact_query read`, `export_read`) keep `offset` / `next_offset` as byte positions; `upbit_orders_*` mirror the exchange's paging.
- A refused call carries one hint: `error_code`, `retryable`, `offending_field`, `requested`, `allowed`, `minimal_fix_hint`. A malformed request (arguments that do not parse, a limit out of range, or `cursor` sent together with its legacy input such as `offset` or `after_sequence`) is refused before any work as a protocol `invalid_params` error carrying this hint with `offending_field`. An argument that does not parse answers `CONTRACT_PARSE` and names `backcraft tool-schema <tool> --action <action>`, with the `--action` part only when the request named an action.

## OAuth scopes and authority boundaries (`10-P0`)

Check this connection's permission with `lab_status.scope.private_api`. The server's
`live_trading_enabled=true` does not mean this connection has trading permission:
- `UNAVAILABLE_ON_THIS_EXPOSURE`: research-only (no private trading access).
- `SCOPED_OAUTH_TRADING_READ`: read-only debrief, ledger review, and audit connection.
- `SCOPED_OAUTH_TRADING_READ_AND_CONTROL`: operator connection approved up to trading control.

Production trading OAuth grants full control to every valid request once the owner verifies the
consent page (omitted `scope`, `mcp`, `mcp trading:read`, or `mcp trading:read trading:control` all
resolve to `SCOPED_OAUTH_TRADING_READ_AND_CONTROL`; unknown scopes are still `invalid_scope`):
- Completing the owner-approved PKCE authorization-code exchange enables the shared managed
  live-order send switch. Token refresh never enables or modifies the managed send switch (and
  never reopens a switch the user turned OFF).
- There is no read-only or research-only grant on this server, so approve consent only when a
  connection with full control and an open send switch is intended.
- On process restart, persisted `trading:control` refresh grants are downgraded to `mcp trading:read`,
  so trading control requires one fresh owner-approved PKCE login (any scope) after a restart.

Refreshing an existing research token alone does not grant trading permission. Do not treat a
successful connection in another chat/host as approval of the current host connection.
`unauthorized_client` is a client registration error, distinct from insufficient token permission:
ask the operator to restore that app's public `client_id` and exact callback registration without
auto-registering an unknown ID or substituting a Desktop token.
The GUI's send ON/OFF applies immediately without a separate settings save. After network/auth
settings change and a restart, sending is OFF until a new `TradingControl` OAuth approval (or
explicit enable).

A tool name being listed is not call permission or live executability. Distinguish the general MCP
research path from the native app's private Upbit path. External Evidence registration through MCP
is retired and not provided. Do not report paper (`paper_session_write` / `paper_review_query`) or
past ended `MOCK` history responses as real accounts/orders. **Never start `MOCK` mode in
`automation_session_write`** (`MOCK` automation mode is retired and `automation_session_write` is
real-account `LIVE` only).

Desktop-only operations (never served over OAuth MCP or CLI):
- Relaxing `ENFORCE_LIVE_APPROVAL` back to `OBSERVE_LEGACY`
- Outflow external account-flow acknowledgements (withdrawals / outgoing coins)
- Clearing emergency stop (`E-STOP`)
- Releasing a `STOPPED` `LIVE` session's claim on manually sold coins
- Raw order execute/test/cancel, manual baseline changes, and Keychain API key registration/replacement/deletion

## Live order control, governance (`08`), capital (`05`), and protection (`02`)

Use `live_order_control` only when explicitly asked to turn live orders ON/OFF. First read from
`status` the actual mode, feature availability, `boot_epoch`, `sequence`, current ON/OFF, and
separate order-approval state. `enable` needs current `expected_epoch`/`expected_sequence`, a new
`request_id`, and exact confirmation `ENABLE_LIVE_ORDER_SENDING`. `disable` also uses current
identity/sequence; confirm with a fresh `status` read after the typed receipt. On a lost response,
check by request lookup with the same `request_id`; never replay an ON receipt from a past boot,
and never report unknown/timeout/failure as ON or OFF success. ON is not session start/resume or
emergency-stop release; OFF locally rejects unsent live decisions and releases their reservations,
but does not cancel already-sent exchange orders or liquidate holdings.

Starting a `LIVE` strategy puts into `automation_session_write` the exact `policy_ref`
(`policy_id`/`revision_id`/`definition_digest`), any listed Upbit `KRW-*` `market` (up to `20`
concurrent distinct-market active sessions per account; `1..=20` markets across collection,
schedules, experiments, portfolios, evidence, and paper sessions; `MAX_MODELS = 84`),
`decision_interval`, explicit `LIVE` mode, optional `approval_id`, and full `risk`. A `LIVE` start
is refused unless `risk` sets all four exit guarantees: `hard_stop_loss_bps` `1..=10_000` (the
strategy's own stop) and the orderbook guard `max_orderbook_age_seconds` `1..=300`,
`max_spread_bps` `1..=10_000`, `max_estimated_slippage_bps` `1..=10_000` (owner-approved values: 5 s,
30 bps, 30 bps; the server never fills them in). `block_warning_market_entries` is optional,
default `false`. With the guard set, an entry is also refused when the bid side could not take the
whole position after it within the same bounds (`EXIT_ESTIMATE_*`). An adoption approval registered
without `hard_stop_loss_bps` cannot match such a start (the stop must equal the approval's), so
re-register it. An older session whose frozen risk lacks any of the four fields is exit-only: every
`BUY` is refused with `LIVE_ENTRY_EXIT_GUARANTEE_MISSING` at admission and at the send claim, while
its sells and hard stop still run. All active sessions on one account share one frozen risk policy;
a start whose risk differs is refused with a message naming the blocking session. A start while the
trading-control grant is inactive is refused with `BLOCKED_EVIDENCE` `LIVE_GRANT_INACTIVE` and
creates no session; only `LIVE_TRADING_DISABLED` still records a `BLOCKED_APPROVAL` row (shown as
"시작되지 않음"), and recalling capital from such a stub applies only to old rows. A `LIVE` session
without a bound, valid capital allocation never buys (`CAPITAL_ALLOCATION_REQUIRED` at admission and
send claim); it may still sell, but only its own coins (a sell above its own net fills is refused with
`MANUAL_HOLDING_PROTECTED`), and its hard stop runs. Strategy exits are sized to the session's own
releasable quantity. An allocated session sizes its orders and its held weight on the smaller of
account equity and its allocation, so a deposit neither buys more nor trims a held position. A new
`LIVE` session never takes over an older session's coins: sells and the hard stop cover only the
session's own fills, and the coins of a `STOPPED`, `FAULTED` or `BLOCKED_APPROVAL` session have no stop.
A start is refused with `CONFLICT` `LIVE_MARKET_HELD_BY_STOPPED_SESSION` (naming the session, quantity
and market) while such a `LIVE` session of the same account and market still holds releasable coins.
Do not answer it by stopping and starting again: the owner must first sell the coins on Upbit or
release the stopped session's position record in the desktop app (a release takes a `STOPPED` session
only, so a `FAULTED` holder is stopped first). Set per-order, daily order amount, max asset exposure, loss limits, order-count, and
freshness limits to the user's intent without inventing numbers or filling missing defaults. Session start/resume, send ON,
and order control require explicit confirmation per single action (never bulk "yes to all").
Position reduction/liquidation (`ask`), `pause`, `stop`, and `EmergencyStop` are never blocked by
daily loss limits, new-entry count limits, orderbook spread/slippage guards, or
`block_warning_market_entries` (Exit-Never-Blocked); risk-increasing `BUY` entries fail closed when
active liquidity or warning-market guards trip (`ORDERBOOK_UNAVAILABLE`, `ORDERBOOK_STALE`,
`ORDERBOOK_INVALID_OR_CROSSED`, `INSUFFICIENT_ORDERBOOK_DEPTH`, `ORDERBOOK_SPREAD_EXCEEDED`,
`ORDERBOOK_SLIPPAGE_EXCEEDED`, `MARKET_INVESTMENT_WARNING_ACTIVE`, `MARKET_CATALOG_UNVERIFIED`,
`MARKET_NOT_LISTED_IN_KRW_CATALOG`). In `upbit_order_preview`, for a limit buy (`limit` `bid`),
passing `stop_price` and `max_loss_krw` instead of `volume` deterministically computes an 8-decimal
coin volume reflecting round-trip fees (5 bps × 2), tick size, and minimum stop distance (15 bps);
pass `check_orderbook: true` or optional `max_spread_bps`/`max_estimated_slippage_bps`/
`max_orderbook_age_seconds` for live/REST orderbook VWAP/slippage/depth validation, and optional
`check_instrument_rules: true` (plus `allow_investment_warning` if explicitly overriding buy blocks
on warning markets) to validate authoritative `tick_size_krw` and investment-warning status.

With `trading:control` permission, use:
- `automation_session_write`: `start`, `pause`, `resume`, `stop`, `set_window`, and inflow-only
  `acknowledge_account_flow`. Pause and stop block new strategy orders (a paused `LIVE` session still
  runs its hard stop, below); neither cancels existing orders, and only a breached hard stop sells.
  - A pure KRW deposit is acknowledged by the server itself on the next comparable account read
    (source `SYSTEM_AUTO_KRW_INFLOW`; sessions keep their state, the loss reference moves by the
    deposit; `external_account_flow.last_auto_acknowledgement {amount_krw, observed_at_utc}`). It
    requires no coin delta, no outflow, nothing locked, no open/reserved orders, no emergency latch,
    a VERIFIED activation reference, no session held or paused for another recovery reason, and a
    comparable read; the sessions' capital allocations do not matter (an unallocated session never
    buys, and an allocated one sizes on the smaller of account equity and its allocation). A read taken for a protective stop is an ordinary read and can auto-acknowledge too. A
    manual acknowledge afterwards returns
    `NO_KRW_DIFFERENCE`. Everything else (withdrawals, coin movements, a day-rollover read, a read
    judged only because it is overdue, a locked balance in any currency such as the owner's resting
    manual order, any failed condition) still fences and needs a manual acknowledgement, which pauses the account's
    running sessions; outflows are desktop-only. After any acknowledgement or a reconciling read,
    fenced sessions settle to `PAUSED` with no reason and need an explicit `resume`.
  - With no `RUNNING`, `PAUSED` or `NEEDS_RECONCILIATION` `LIVE` session on the account there is
    nothing to fence: a divergent read is recorded and returns OK and the private feed stays ready,
    while admission and the send claim still refuse on the ledger. The acknowledgement can then be
    made through a `STOPPED` `LIVE` session, which stays `STOPPED`.
  - Hard stop while paused or fenced: a `LIVE` session keeps its hard stop when it is
    `NEEDS_RECONCILIATION` with `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`, `PAUSED` with that
    reason, or `PAUSED` with no recovery reason (an explicit Pause keeps the stop; to place no orders
    use `stop`, the emergency latch or the send switch). Entries and strategy exits stay refused; the
    stop is a market sell of the session's own coins only, never a buy, never blocked or delayed by
    the orderbook guards (event detail `admission_class: "PROTECTIVE_EXIT_UNDER_FENCE"`). It is refused
    under the emergency latch, send OFF, an inactive trading-control grant, unresolved own orders, a
    coin shortfall against the fill ledger (a surplus is the owner's and only the session quantity is
    sold), or a stale balance read or feed. A stale current mark
    (`LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH`) no longer refuses it. When the position facts lag the
    ledger (`BLOCKED_EVIDENCE`/`CONFLICT`) the stop takes one fresh account read and retries once;
    what still fails holds for that bar. Any other recovery reason (order readback
    `ORDER_READBACK_REQUIRED`, restart, a candle gap), `STOPPED`, `FAULTED` and `BLOCKED_APPROVAL`
    have **no** stop. `protection_active` and `protection_availability` are computed for `RUNNING`
    only, so in the paused or fenced scope they read inactive / `BLOCKED` (`SESSION_NOT_RUNNING`)
    although the hard stop is judged.
  - `automation_session_write(action="set_window")` replaces **both** `active_from` and `active_until`
    together on any non-`STOPPED` session (omitted/`null` clears that boundary; starts or resumes
    nothing), requires whole-second UTC RFC3339 timestamps (`:SSZ`, zero subseconds,
    `active_from < active_until`, `active_until > now`), and requires `risk.hard_stop_loss_bps`
    (`1..=10_000`) whenever either bound is non-null; post-expiry (`now >= active_until`), new buy
    entries are blocked (`OUTSIDE_ACTIVE_WINDOW`), flat sessions with no open order stop cleanly,
    and sessions holding a position stay `RUNNING` (never force-sold) so hard stop-loss protection
    and risk-reducing exits continue protecting the position.
- `automation_adoption_write` (`08`): `register_approval` (enforces `criteria_frozen_at_utc <= evaluation_completed_at_utc`
  and rejects single-field tampering), `set_adoption_policy` (relaxing `ENFORCE_LIVE_APPROVAL` to
  `OBSERVE_LEGACY` requires Desktop authority), and `bind_approval`. Under `ENFORCE_LIVE_APPROVAL`,
  `LIVE` start requires a matching `approval_id` (`APPROVAL_REQUIRED_BY_POLICY`; legacy sessions
  observe first via `approval_check` and bind separately). Mid-run approval expiry
  (`APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED`) blocks new buys while permitting healthy risk-reducing
  exits without auto-liquidating/auto-pausing and without ever bypassing `LiveOrderControl` send OFF,
  emergency stop, or reconciliation fences (the only order admitted outside `RUNNING` is the hard stop under `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION` or a plain pause, which sells the session's own coins only).
- `automation_capital_write` (`05`): `set_account_cap`, `allocate_capital`, `update_allocation`,
  `recall_capital`, `bind_allocation_session`. Account capital caps are hard upper bounds, order
  cash+fee reservation executes in one atomic SQLite transaction with 5-way segregation (manual
  `UserHeld`, external flows, unresolved orders, held funds, allocated cash), and legacy sessions
  without an allocation record stay `capital_allocation: null` (`unattributed_legacy_session: true`,
  never guessed or backfilled).
- `trading_control`: emergency pause/stop/resume control. Keep `request_id` and sequence; on
  uncertain outcomes, reuse the original `request_id` and perform durable readback
  (`automation_session_query(action="request")`, `job_control(get)`, or control `action: "request"`).

For `02` position protection visibility, read `protection_availability` from
`automation_session_query(action="dashboard")`: `status` (`READY` / `NO_POSITION` / `BLOCKED` /
`UNKNOWN`), `strategy_quantity`, `hard_stop_configured`, and `blockers[]`. `READY` reports satisfied
local stop-loss prerequisites only — never a standing exchange order or fill guarantee. For
independent monitoring that detects host power-off, sleep, or network isolation (`HEARTBEAT_EXPIRED`),
run `scripts/python/protection_watch.py --directory <0700-inbox> --session-id <id> --max-age-seconds <n> [--once]`
on an **independent host or external Heterarchy watcher** (never opening Backcraft's data root or
holding tokens).

The desktop app (Tauri v2 + React 19) is a read-first monitoring and safety switchboard with 6
workspaces (`홈`, `전략 · 백테스트`, `모의투자`, `실투자`, `서버 · 시스템`, `웹소켓`). AI agents (MCP and the `backcraft` CLI)
handle strategy authoring, backtest runs, and paper/live session start; the desktop app provides
monitoring, pause/resume/stop, cancelling owned open orders, `LIVE SEND` (default OFF), and `E-STOP`.

## Review, settlement (`03`·`04`·`06`·`07`), paper (`01`), and research (`09`)

For real records check `upbit_orders_closed`, `upbit_order_get`, and the per-session ledger's source
and mode. Migration `0031` persists monotonic fill `receipt_sequence` (flagging legacy inferred order
with `receipt_order_inferred`) and allocates multi-fill fees proportionally by executed value (`funds`).
For loss limits check the basis of `effective_loss`; `activation_loss_limit_krw` is an explicitly
chosen cumulative loss limit since start, not the midnight basis, and is never reset by restart,
resume, or a new session. See [trading control and history guide](../../docs/live-trading-mcp.md).

For review use `automation_session_query` actions:
- Core & governance/capital reads: `decisions`, `decision`, `performance`, `dashboard`,
  `approval_check`, `approval_get`, `approvals`, `adoption_policy`, `adoption_audit`,
  `account_capital_cap`, `session_capital`, `capital_allocations`, `capital_events`.
- `automation_session_query(action="period_review")` (`04`): for long-running sessions exceeding the
  50,000-fact / 32 MiB whole-session cap, query by `kst_date` or explicit UTC range with pinned
  `ledger_version` and carry-forward opening state (never turning a limit error into a zero-trade day).
- `automation_session_query(action="trade_episodes")` (`06`): `0 -> >0 -> 0` trade-episode journals
  in `receipt_sequence` order (single fee deduction, `UNKNOWN_INTRABAR_RESOLUTION` fail-closed
  MFE/MAE, matching `performance.episode_summary`).
- `automation_session_query(action="daily_settlement")` (`07`): account-level composite KST
  settlements (independent 4-way equity decomposition, per-session `source_digest` preservation,
  composite `session_digests` non-masking, and pre-migration-0031
  `ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY` boundary; import verified Alexandria receipts through
  the sole database owner via CLI `daily_debrief_receipt`).

Read source candles, indicators, reasons, and policy traces as stored; never recompute with current
prices. Receive live CSV and performance files via private `export_manifest`/`export_read` after
verifying snapshot and file/chunk SHA-256 (never via research `artifact_query`). Preserve null/reason
for unconfirmed initial holding cost, fills, and valuation, and never turn cash flows into P&L or
account capital into strategy capital.

For real-time paper review, check actual schemas of `paper_session_query` and CLI read-only
`paper_review_query` (`decision`/`audit_rules`/`audit_indicators`/`compare_contract`/`shadow`/`counterfactual`).
Start manual review with `paper_session_query(action="review_events")`, pin `as_of_sequence`, and
follow `after_sequence`. For current state read `request` by `configuration.request_id` (existing
`list`/`get`/`events` can trigger polling/reconciliation, so never use them as pure-read fallbacks).
Distinguish `RECOVERY_REQUIRED` causes in paper sessions (`01`): `FEED_GAP` is an unconfirmed or
broken continuity gap requiring investigation, whereas verified exchange no-trade/maintenance gaps
are persisted as `ProviderAbsenceSpan` (`PROVIDER_GAP` blocks only when absence proof is missing or
contradicted). For `09` walk-forward provenance (`assumptions_provenance`, `eliminated_candidates`)
and shared-capital `execution_constraints`, follow `backcraft-research`.

Also available on MCP (and CLI `backcraft call`): `realtime_status` for feed state,
`market_catalog_query` for the full Upbit `KRW-*` spot catalog (`search`, `markets`,
`exclude_investment_warnings`, `include_instruments`, `limit` `1..=500`, returning Korean/English
names, `investment_warning`, `caution` flags, and authoritative `tick_size_krw`),
`market_microstructure_query` for public Upbit orderbook (`1..=30` levels), recent trades (`1..=200`),
trade-tape summary, and optional exact-Decimal VWAP/slippage liquidity estimation (`source`:
`realtime_or_rest` / `realtime_only` / `rest_only`), `policy_delete_query`/`policy_delete_write`
for policy delete inventory/audit, and `result_query(action="equity_chart")` for downsampled chart curves.

Start any LIVE "what is happening and what do I do" question with read-only `live_status` (optional
`session_id`): server-computed `state`, `alert`, strategy window, the one `next_action` with `who`
(`NONE`/`AI`/`AI_OR_OWNER`/`OWNER_DESKTOP`) and `tool_hint`, and account vs strategy-bought
`holdings`. The desktop band shows this same projection. For cross-session results use
`portfolio_overview` (LIVE and PAPER books, never summed). Both need `trading:read` over MCP (or the
desktop); `backcraft tools`/`tool-schema` list them, but `backcraft call` refuses them by design with
`CONFLICT` (`private Upbit account, order and control tools require the native desktop capability or
an explicitly scoped OAuth trading grant`), so use the MCP route. Read
[live_status](references/mcp-live_status.md) and
[portfolio_overview](../backcraft-results/references/mcp-portfolio_overview.md) before first use.

Related workflow skills:
- Simple experiments & paper starts: [backcraft-experiment](../backcraft-experiment/SKILL.md)
- Sweeps, walk-forward & shared-capital research: [backcraft-research](../backcraft-research/SKILL.md)
- Result analysis, episodes, daily settlement & file receipt: [backcraft-results](../backcraft-results/SKILL.md)
- Storage inspection, backups & approved deletion: [backcraft-maintenance](../backcraft-maintenance/SKILL.md)

## Tools run through the CLI

The 12 tools in `lab_status.cli_only_tools` are not served on the public or OAuth MCP list:
`collection_schedule`, `daily_debrief_receipt`, `paper_review_query`, `paper_session_write`,
`plan_backtest`, `policy_write`, `portfolio_backtest`, `preflight_backtest`, `research_suite`,
`resource_delete_preview`, `resource_hard_delete`, `storage_maintenance`.

Run them in a shell on the server host through the running server's `.cli-endpoint.json`:
- `backcraft tools` — list reachable tools (`read`/`write`/`destructive` and summary).
- `backcraft tool-schema <tool> [--action <name>] [--pretty]` — print input JSON Schema (`--action`
  narrows tagged tools to one variant).
- `backcraft call <tool> --request <file | -> [--pretty]` — invoke a tool on the running server;
  success is stdout JSON with exit code 0, tool error is stderr JSON with exit code 1.
- Binary fallback if `backcraft` is not on `PATH`: `~/Applications/Sky Backcraft.app/Contents/MacOS/backcraft`.
- Data root auto-discovery order: `--data-root` → non-empty `BACKCRAFT_DATA_ROOT` → `data` (if
  `data/.cli-endpoint.json` exists) → desktop app root `~/Library/Application Support/Sky Backcraft/research`
  (if its server runs). If HTTP proxy variables are set, pass `NO_PROXY=127.0.0.1`.
- Offline direct CLI boundary: when a server owns a data root, **never** run direct-open commands
  (`policy-write`, `research-suite`, `collection-schedule`, `storage-maintenance`, `backup`, `restore`,
  `plan`, `collect`) against that root and never open SQLite directly. `backcraft daily-debrief-receipt`
  auto-routes via `.cli-endpoint.json` (`daily_debrief_receipt`) whenever a server owns the root and
  falls back to verified direct SQLite open only when offline. Pure offline/export commands
  (`preflight`, `daily-debrief`, `verify-export`, `replay-export`, `metrics-review`,
  `reproduction-package`, `shadow-compare`) do not open the data root.
- Per-tool CLI examples live in each workflow skill's `references/cli-<tool>.md`; MCP-only
  trading reads (`live_status`, `portfolio_overview`) have `references/mcp-<tool>.md` pages.
- Separate CLI-capable host agents (running `backcraft tools`, `backcraft tool-schema`, and
  `backcraft call` on the server host) from remote-MCP-only agents: without a shell on the server
  host, delegate CLI-only steps to the designated host executor with the exact command and typed
  request JSON and ask them to paste back the result. Do not pretend to have run it or substitute
  another MCP tool, and **never** include trading tokens, Upbit API keys, or owner approval codes in
  handoff artifacts.

## Realtime market data and account connection check

If the installed server's tool list has `realtime_status`, read the actual connection state and
per-market readiness separately from `lab_status` transport/capabilities. Active realtime paper
(`paper_session_write`) and `LIVE` automation (`automation_session_write`) share one Rust public
WebSocket and subscribe `myOrder`/`myAsset` together on one private connection. With no active market
subscription, public connection `IDLE`/0 is normal. Private `READY` means REST initial reconciliation
and stream recovery are ready; it does not mean live orders ON or strategy `RUNNING`.

Both streams reconnect by themselves with jittered backoff and no attempt cap; while waiting,
`realtime_status` shows `retry {attempt, backoff_ms, next_retry_at_utc}` on that feed. The delay
starts at 500 ms, doubles to a 30 s cap, and adds 0..25% jitter within the cap. The private feed is
shown only with `trading:read`: without it (and always on the loopback CLI, which cannot read
private data) private reads `UNAVAILABLE` with zero counters. That is not a disconnect; check the
private feed from the desktop or an OAuth `trading:read` connection. An authentication failure (401/403: `failure_code`
`AUTHENTICATION*`) is terminal: `ERROR` with no `retry`. Report it; a human fixes the API key or
allowed IP and restarts the private lane. `realtime_private_restart` is desktop-only and limited to one
restart per 15 seconds (an earlier call returns `RATE_LIMITED` with `retry_after_ms` and starts
nothing); do not ask for it on a transient disconnect.

REST handles initial history, closed-candle reconciliation, gap recovery, and order sending; SSE
delivers only permission-appropriate state snapshot/invalidation. Never stream raw market data to an
LLM or replace the strategy engine with repeated LLM calls. Past research uses immutable datasets. A
forming candle, Pong, or connection count alone does not prove decision readiness or a fill.

After re-auth or restart, read `live_order_control` status and `trading_control` status anew.
Perform only the ON/Resume the user explicitly requested, with the current epoch/sequence and a new
`request_id`; if the response is unclear, look up the durable receipt/state. If already ON from a new
OAuth approval, do not repeat `enable`. Global Resume does not create a new session or resume stopped
sessions or collection schedules. Never send real orders, cancels, or transfers for testing.

Connection, recovery, and SSE capacity contracts follow the [realtime feed guide](../../docs/realtime-feeds.md).

## Updating an existing connection and stored decision reasons

Plugin skill update, server deployment, host tool-list refresh, and OAuth re-auth are separate steps.
Keep the existing Primary connection, App ID, and MCP URL, and refresh the tool list in the host.
Request re-auth only on an actual auth error. A restart can turn sending OFF and a new financial
OAuth approval can turn it ON, so never repeat re-auth, `enable`, or Resume merely to verify reads.

For buy/no-buy reasons read `recorded_decision` from `paper_review_query(action="decision",selection=...)`
(CLI `backcraft call`) or `automation_session_query(action="decision",session_id,intent_id)`.
Distinguish condition values at the time, `TRUE`/`FALSE`/`UNKNOWN`/`NOT_EVALUATED`, strategy
direction, post-constraint direction, and orders/fills. If `recorded_decision` is absent or the
original trace was not recorded, report `NOT_CAPTURED`. Never fabricate past reasons by recomputing
current indicators or by LLM review. Distinguish waiting for data readiness from waiting for
post-evaluation admission by stored `DECISION_DEFERRED` preparation/admission deferral facts.

Check `source_digest` in operational responses. Even with a new skill, an old server may lack new
fields or events; do not report a plugin update as server migration or deployment complete. For
detailed scope follow the [recorded decisions and input protection contract](../../docs/recorded-decisions-and-input-lifetime-2026-10-24.md).
