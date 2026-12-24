---
name: backcraft-connect
description: Check the Sky Backcraft local loopback MCP connection and role (`read` / `control`), MCP vs CLI tool routing, realtime readiness, and LIVE controls, governance and protection. Use for connection or auth errors, CLI vs MCP dispatch, LIVE writes, and telling paper from live trading.
---

# Sky Backcraft connection, local trading role and LIVE control

Use this skill first for connection, authentication and "which tool, which lane" questions, and for
every LIVE write: session start/pause/resume/stop/window, adoption approvals, capital, the send switch
and emergency control. Other work: policies, collection, backtests and paper sessions →
[backcraft-experiment](../backcraft-experiment/SKILL.md); sweeps, walk-forward and shared capital →
[backcraft-research](../backcraft-research/SKILL.md); results, LIVE review, settlements and files →
[backcraft-results](../backcraft-results/SKILL.md); storage and deletion →
[backcraft-maintenance](../backcraft-maintenance/SKILL.md).

## Endpoint rule

One function lives on exactly one endpoint.

- **MCP (loopback `127.0.0.1` only)** serves only the tools that need a local trading role or show the private feed.
  When `--trading-mcp` is enabled (with Upbit API keys connected), `/mcp` requires a `0600` `.mcp-endpoint.json`
  loopback bearer token (`read_token` or `control_token`) and lists 14 tools: `realtime_status`, `live_status`,
  `portfolio_overview`, `automation_session_query`, `automation_session_write`, `automation_adoption_write`,
  `automation_capital_write`, `live_order_control`, `trading_control`, `upbit_account_balances`,
  `upbit_order_chance`, `upbit_order_get`, `upbit_orders_open`, `upbit_orders_closed`.
  Connect local agents (Codex, Gemini, Claude, and other local MCP clients) via `backcraft mcp-stdio --role <read|control> [--data-root <dir>]`.
  Without `--trading-mcp`, Local `/mcp` is tokenless and lists `realtime_status` only.
- **CLI** (`backcraft call <tool>` on the server host) serves the other 32 tools, `lab_status`
  included: research, data, market screening (`market_screener_query`), results, paper, maintenance,
  `upbit_order_preview` and `probe_upbit`. It
  never reaches private account reads, live orders or controls. The authoring and maintenance tools
  among them are `collection_schedule`, `daily_debrief_receipt`, `paper_review_query`,
  `paper_session_write`, `plan_backtest`, `policy_write`, `portfolio_backtest`,
  `preflight_backtest`, `research_suite`, `resource_delete_preview`, `resource_hard_delete` and
  `storage_maintenance`.
- **Desktop only**: turning `LIVE SEND` ON (`live_order_control(action="enable")`), `realtime_private_restart`,
  `upbit_order_reconcile`, and the human-only acts below.
- **One schema per tool**: `cli_skill_guide/schema/tools/<tool>.json` is exactly what the server serves on every
  lane; `backcraft tool-schema <tool>` prints the same schema. There is no MCP variant of a CLI tool.
- **Removed**: OAuth 2.1 / DCR (`--oauth`, `oauth-clients.json`), Cloudflare Tunnel / public domain (`--public-url`,
  `--allow-host`, `--allow-network-bind`, `public-research`), `--public-no-auth`, `--auth-token`,
  `upbit_order_test`, `evidence_register`, and `plugin-marketplace/`. Do not suggest them.
- `backcraft mcp-selfcheck [--url http://127.0.0.1:8130/mcp]` is a tokenless round trip (initialize,
  tools/list, call `realtime_status`). It passes against tokenless Local `/mcp`; a `--trading-mcp` `/mcp`
  answers 401 without a valid bearer token.

A listed tool is neither call permission nor live executability: every call re-checks the role and server state.

## 1. Check the connection

1. Call MCP `realtime_status` ([schema](../cli_skill_guide/schema/tools/realtime_status.json)).
   `caller.auth` is `local_bearer` (Trading MCP), `none` (Local) or `desktop_bearer`.
   `realtime_status.caller.private_api` is this connection's role:
   - `LOCAL_TRADING_READ_AND_CONTROL`: Trading MCP connected with `control_token` (`--role control`). Permits live
     reads, session/adoption/capital/trading control writes, and `live_order_control(disable)` (enabling `LIVE SEND`
     is Desktop-only).
   - `LOCAL_TRADING_READ`: Trading MCP connected with `read_token` (`--role read`). Read-only access to private
     feeds, balances/orders, `live_status`, `portfolio_overview`, `automation_session_query`, and control
     `status`/`request` readback; mutating writes are refused.
   - `UNAVAILABLE_ON_THIS_EXPOSURE`: no private access (Local `/mcp` without `--trading-mcp`).
   - `DESKTOP_READ_ONLY_AND_CONTROL`: the native desktop app (the sole lane that may enable `LIVE SEND`).
   The server's `live_trading_enabled=true` does not mean this connection may trade.
2. If MCP lists only `realtime_status`, every other step is CLI.
3. With a shell on the server host, run `backcraft tools` and CLI `lab_status` for `code_revision`,
   `source_digest`, `implementation_status`, `tool_envelope_version`, `cli_only_tools` and limits.
   `VERIFIED` is build evidence for that `source_digest`, not proof of profitability or a working client;
   `IMPLEMENTED_UNVERIFIED` is not an absent feature.
4. Pick the lane per step from the endpoint rule. Never substitute an MCP tool for a CLI step.

Stop conditions: report an auth or permission failure as an auth failure; never bypass it by disabling auth,
switching to a desktop endpoint or borrowing another role's token. An `INSUFFICIENT_PERMISSIONS` error on a
`read` connection means that action requires a `control` role (or the Desktop app for human-only acts such as
turning `LIVE SEND` ON).

## Local loopback trading auth (`backcraft mcp-stdio`)

When `backcraft mcp-serve --trading-mcp` (or the Desktop app with **로컬 Trading MCP 노출** enabled and Upbit
API keys registered in Keychain) runs, it binds strictly to `127.0.0.1` and writes an atomic `0600` descriptor
`<data-root>/.mcp-endpoint.json` (`backcraft-mcp-endpoint-v1`) containing two per-process 64-hex tokens:
`read_token` (`read`) and `control_token` (`control`). Both tokens rotate on every restart and the descriptor is
removed on clean shutdown.

- Register two role-separated stdio MCP entries in local agent MCP configs (never hardcode tokens or ports):
  - Read-only agents (research/debrief/risk monitors): `backcraft mcp-stdio --role read [--data-root <dir>]`
  - Execution operators: `backcraft mcp-stdio --role control [--data-root <dir>]`
- Connecting via `mcp-stdio` (either role) **never** turns `LIVE SEND` ON. `LIVE SEND` boots OFF on every process
  start and can only be enabled by the owner on the Desktop app.
- **Never** enter, store, or include trading tokens, `.mcp-endpoint.json` contents, or Upbit API keys in chat,
  skill files or handoff artifacts.

## CLI lane

The user manual is [CLI.md](../cli_skill_guide/CLI.md), with one page per tool beside it in `cli_skill_guide/` (for example
[lab_status](../cli_skill_guide/lab_status.md)). Essentials:

- `backcraft tools`, `backcraft tool-schema <tool> [--action <name> | --actions]`,
  `backcraft call <tool> --request <file | -> [--wait | --wait-job [--timeout-secs <1..=3600>]]`.
  Success is stdout JSON with exit 0; `--wait` / `--wait-job` polls job-returning calls (`collect_data`,
  `run_backtests`, `portfolio_backtest`, `research_suite`, etc.) until a terminal state and returns the
  terminal job JSON; a tool error is stderr JSON `{tool, code, error, hint}` with exit 1.
- The CLI reaches the server that owns the data root through `.cli-endpoint.json` and never opens the
  database. While a server owns a root, never run direct-open commands against it and never open SQLite
  yourself. With no server you get `NETWORK_UNAVAILABLE`: tell the user; do not start one.
- Host handoff: an agent without a shell on the server host gives the designated host executor the exact
  command, the typed request JSON and prior IDs/digests, and asks for the pasted result. Do not pretend to
  have run it or substitute an MCP tool, and **never** include trading tokens or Upbit API keys in handoff
  artifacts.

## Tool envelope 1.0

Under `lab_status.tool_envelope_version: "1.0"`:
- A list answer holds `items`, `returned_count`, `total_count` (`null` when not counted) and
  `next_cursor`, sometimes under a wrapper key (`page`, `data`). Send `next_cursor` back unchanged as
  `cursor`; `null` is the last page. Exceptions: `automation_session_query
  ledger` answers `orders`/`fills`; byte reads (`artifact_query read`, `export_read`) keep byte
  `offset`/`next_offset`; `upbit_orders_*` follow the exchange's paging.
- A refusal carries one hint: `error_code`, `retryable`, `offending_field`, `requested`, `allowed`,
  `minimal_fix_hint`. A malformed request is an `invalid_params` protocol error with that hint; an
  argument that does not parse answers `CONTRACT_PARSE` and names `backcraft tool-schema <tool>`. Apply
  the minimal fix; never retry unchanged.

## 2. LIVE: read before acting

1. Start any "what is happening, what do I do" question with `live_status` (optional `session_id`;
   [usage](references/mcp-live_status.md)). Branch on `state`, `next_action.{id,who,enabled}` and
   `detail_codes`; `alert: true` is the first thing to tell the owner; relay `*_ko` text verbatim.
   `who: OWNER_DESKTOP` means tell the owner, there is no MCP route.
2. For session detail use `automation_session_query`
   ([schema](../cli_skill_guide/schema/tools/automation_session_query.json)) `dashboard`, `decisions`,
   `decision`, `performance`; for real exchange records `upbit_orders_closed`, `upbit_order_get`,
   `upbit_orders_open`, `upbit_account_balances`, `upbit_order_chance`. Cross-session results:
   `portfolio_overview` ([usage](../backcraft-results/references/mcp-portfolio_overview.md)).
   Analysis of these reads follows backcraft-results.
3. Records are readable with sending OFF. A read or review is never approval to resume, acknowledge or
   turn sending ON. Paper sessions (`paper_session_write` / `paper_review_query`, CLI) and past ended
   `MOCK` rows are never real accounts or orders.

## 3. LIVE writes

Every MCP write needs `LOCAL_TRADING_READ_AND_CONTROL` (`--role control`), and:
- an explicit owner go for each single action (session start/resume, trading control); never a
  bulk "yes to all".
- a new `request_id` per new intent. On timeout or `OUTCOME_UNKNOWN`, reuse the same `request_id` and read
  back (`automation_session_query(action="request")`, control `action: "request"`); never report unknown
  as success or failure, never resubmit under a new ID.
- a fresh `live_status` read after it, instead of assuming the new state.
- never real orders, cancels or transfers for testing. **Never start a `MOCK` session**: `MOCK`
  automation is retired, `automation_session_write` is real-account `LIVE` only, and paper trading uses
  CLI `paper_session_write`.

### Send switch: `live_order_control`

Only when explicitly asked ([schema](../cli_skill_guide/schema/tools/live_order_control.json)).
1. `status`: read mode, availability, `boot_epoch`, `sequence`, ON/OFF and the separate order-approval
   state (`read` or `control` role).
2. **`enable` is Desktop-only**: MCP `control` calls to `live_order_control(action="enable")` are refused
   by the server (`OWNER_DESKTOP`). Ask the owner to flip `LIVE SEND` ON in the Desktop app with
   confirmation `ENABLE_LIVE_ORDER_SENDING`.
3. `disable` is permitted over MCP `control` (and Desktop) with current `expected_epoch`/`expected_sequence`
   and a new `request_id`.
4. Confirm with a fresh `status`. On a lost response look up the same `request_id`; never replay an ON
   receipt from a past boot.
ON is not a session start/resume or emergency-stop release. OFF rejects unsent live decisions and frees
their reservations, but cancels no sent exchange order and sells nothing.

### Start a LIVE session: `automation_session_write` `start`

[Schema](../cli_skill_guide/schema/tools/automation_session_write.json). Required: exact
`policy_ref` (`policy_id`/`revision_id`/`definition_digest`), a listed Upbit `KRW-*` `market` (up to `20`
concurrent distinct-market active sessions per account), `decision_interval`, explicit `LIVE`, full
`risk`, and `approval_id` when the adoption policy requires it. Decision rules:
- `risk` must set all four exit guarantees: `hard_stop_loss_bps` `1..=10_000`, and the orderbook guard
  `max_orderbook_age_seconds` `1..=300`, `max_spread_bps` `1..=10_000`, `max_estimated_slippage_bps`
  `1..=10_000` (owner-approved 5 s / 30 bps / 30 bps; the server never fills them in).
  Optional ratcheted protection fields (`trailing_stop_bps`, `breakeven_trigger_bps`,
  `breakeven_offset_bps`, requiring `hard_stop_loss_bps`) tighten protection intrabar and on finalized
  candles as episode peak advances (stop level never loosens; intrabar realtime WS orderbook/trade ticks
  trigger immediate protective market exits before candle close without mutating the candle cursor).
  `block_warning_market_entries` is optional, default `false`. Set per-order, daily amount, exposure,
  loss, order-count and freshness limits to the user's intent; never invent numbers or fill defaults.
- With the guard set, an entry the bid side could not exit within the same bounds is refused
  (`EXIT_ESTIMATE_*`). An older session whose frozen risk lacks any of the four is exit-only: every `BUY`
  is refused with `LIVE_ENTRY_EXIT_GUARANTEE_MISSING`; its sells and hard stop still run.
- All active sessions on one account share one frozen risk policy; a differing start is refused naming
  the blocking session. A start while the trading-control grant is inactive is refused with
  `BLOCKED_EVIDENCE` `LIVE_GRANT_INACTIVE` and creates nothing; only `LIVE_TRADING_DISABLED` still records a
  `BLOCKED_APPROVAL` row ("시작되지 않음"); recalling capital from such a stub applies only to old rows.
- A new session never takes over an older session's coins. `CONFLICT`
  `LIVE_MARKET_HELD_BY_STOPPED_SESSION` means a `STOPPED`, `FAULTED` or `BLOCKED_APPROVAL` session of the
  same account and market still holds releasable coins: the owner sells them on Upbit or releases that
  record on the desktop (a `FAULTED` holder is stopped first). Stopping and restarting does not help.
- A session without a bound, valid capital allocation never buys (`CAPITAL_ALLOCATION_REQUIRED` at
  admission and send claim); it may sell only its own coins (`MANUAL_HOLDING_PROTECTED` beyond its net
  fills). An allocated session sizes orders and held weight on the smaller of account equity and its
  allocation, so a deposit neither buys more nor trims a position.

### Tactical direct order: `tactical_order`

`automation_session_write(action="tactical_order")` (loopback Trading MCP `--role control` or Desktop,
`LIVE` `RUNNING` sessions only) submits one audited tactical market `BID` (`quote_amount_krw`) or `ASK`
(`volume` or `sell_fraction` in `(0, 1]`) inside the target session's capital allocation, risk limits,
orderbook liquidity guard (on `BID`), and own-coin ledger scope (on `ASK`, never touching `UserHeld`),
with `request_id` idempotency, `expected_sequence` CAS, and mandatory `rationale`, without mutating the
session's finalized candle cursor or policy evaluator checkpoint. It still requires active `LIVE SEND`,
unlatched `trading_control`, and fresh evidence.

### Active window: `set_window`

`automation_session_write(action="set_window")` on any non-`STOPPED` session replaces **both**
`active_from` and `active_until` together (omitted/`null` clears that bound; it starts or resumes
nothing). Timestamps are whole-second UTC RFC3339 (`:SSZ`), with `active_from < active_until` and
`active_until > now`; `risk.hard_stop_loss_bps` (`1..=10_000`) is required whenever either bound is
non-null. Outside the window new buys hold with `OUTSIDE_ACTIVE_WINDOW`. After expiry
(`now >= active_until`) a flat session with no open order stops cleanly, while a session holding a
position stays `RUNNING` and is never force-sold, so the hard stop and risk-reducing exits keep
protecting it.

### Adoption approvals (`08`) and capital (`05`)

- `automation_adoption_write` ([schema](../cli_skill_guide/schema/tools/automation_adoption_write.json)):
  `register_approval` (requires `criteria_frozen_at_utc <= evaluation_completed_at_utc`, rejects
  single-field tampering), `set_adoption_policy`, `bind_approval`. Non-desktop `LIVE`
  `register_approval` requests are bounded to `approved_capital_krw <= 100,000` KRW, a declared
  `hard_stop_loss_bps`, and `approved_capital_krw * hard_stop_loss_bps / 10_000 <= 20,000` KRW;
  requests above those trial limits return `DESKTOP_APPROVAL_REQUIRED` and stay queued for native
  desktop review (`automation_session_query(action="rejected_adoption_requests")`). Under
  `ENFORCE_LIVE_APPROVAL` (the fail-closed default even before an explicit policy row is written) a `LIVE` start needs a matching `approval_id` (`APPROVAL_REQUIRED_BY_POLICY`);
  legacy sessions are observed with `approval_check` and bound separately. An approval registered
  without `hard_stop_loss_bps` cannot match a start: re-register it. Relaxing to `OBSERVE_LEGACY`
  is desktop-only.
- Mid-run approval expiry (`APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED`) and strategy loss limits block new buys
  but let healthy risk-reducing exits proceed; nothing auto-liquidates or auto-pauses, and nothing
  bypasses send OFF, the emergency stop or reconciliation fences.
- `automation_capital_write` ([schema](../cli_skill_guide/schema/tools/automation_capital_write.json)):
  `set_account_cap`, `allocate_capital`, `update_allocation`, `recall_capital`,
  `bind_allocation_session`. Non-desktop callers may only tighten an existing account cap (initial
  creation, raising any `max_*` field, or lowering `account_held_funds_krw` returns
  `DESKTOP_APPROVAL_REQUIRED`), and non-desktop `LIVE` allocations/updates are bounded to
  `<= 100,000` KRW allocated and `<= 20,000` KRW `max_loss_krw` (`DESKTOP_APPROVAL_REQUIRED`).
  Binding an allocation to a session requires matching `market`, `decision_interval`,
  `max_daily_notional_krw` / `activation_loss_limit_krw` alignment with the approval, and a
  session `hard_stop_loss_bps` present and `<= approval.hard_stop_loss_bps` on all exposures.
  Account caps are hard upper bounds; cash+fee reservation is one atomic transaction with 5-way
  segregation (manual `UserHeld`, external flows, unresolved orders, held funds, allocated cash).
  Legacy sessions without an allocation stay `capital_allocation: null`
  (`unattributed_legacy_session: true`), never guessed or backfilled.

### Pause, stop and emergency: `trading_control`

`pause` and `stop` block new strategy orders; neither cancels existing orders. `trading_control`
([schema](../cli_skill_guide/schema/tools/trading_control.json)) is the global emergency pause/stop/resume;
keep its `request_id` and sequence and read back with `action: "request"` on doubt. Global Resume
creates no session and resumes no stopped session or collection schedule. The `stop_report` separates
strategy holdings (`StrategyAcquired`) from the user's untouched holdings (`UserHeld`).

### Exits are never blocked

Reduction/liquidation (`ask`), `pause`, `stop` and `EmergencyStop` are never blocked by UTC-day daily loss
(`max_daily_loss_krw`, reset from each new UTC day's first fresh baseline) or cumulative activation loss
(`activation_loss_limit_krw`), entry-count limits (`max_open_orders`, `max_orders_per_interval`), missing
marks on non-session held coins (which block new `BUY` entries fail-closed while allowing restart/order
reconciliation and exits), orderbook guards or `block_warning_market_entries`. Risk-increasing `BUY` entries fail
closed when a guard trips (`ORDERBOOK_UNAVAILABLE`, `ORDERBOOK_STALE`, `ORDERBOOK_INVALID_OR_CROSSED`,
`INSUFFICIENT_ORDERBOOK_DEPTH`, `ORDERBOOK_SPREAD_EXCEEDED`, `ORDERBOOK_SLIPPAGE_EXCEEDED`,
`MARKET_INVESTMENT_WARNING_ACTIVE`, `MARKET_CATALOG_UNVERIFIED`, `MARKET_NOT_LISTED_IN_KRW_CATALOG`).
Strategy exits are sized to the session's own releasable quantity.

**Hard stop while paused or fenced.** A `LIVE` session keeps its hard stop when `NEEDS_RECONCILIATION`
with `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`, `PAUSED` with that reason, or `PAUSED` with no recovery
reason (an explicit Pause keeps the stop; to place no orders use `stop`, the emergency latch or the send
switch). That stop is a market sell of the session's own coins only, never blocked by the orderbook guards
(`admission_class: "PROTECTIVE_EXIT_UNDER_FENCE"`). It is refused under the emergency latch, send OFF, an
inactive grant, unresolved own orders, a coin shortfall against the fill ledger, or a stale balance read
or feed (a stale current mark, `LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH`, no longer refuses it); when position facts lag the ledger it takes one fresh
account read and retries once. Any other recovery reason (`ORDER_READBACK_REQUIRED`, restart, a candle
gap), `STOPPED`, `FAULTED` and `BLOCKED_APPROVAL` have **no** stop.

### Account flows

A KRW deposit/withdrawal or a coin moved outside the app that the ledger cannot explain fences every
`RUNNING` `LIVE` session of the account, and every `PAUSED` one without a recovery reason, into
`NEEDS_RECONCILIATION` (recovery reason `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`, error and loss reason
`LIVE_ACCOUNT_FLOW_UNRECONCILED`); a session held for another reason keeps it.
- A pure KRW deposit is acknowledged by the server on the next comparable read (source
  `SYSTEM_AUTO_KRW_INFLOW`, no pause, loss reference moved by the deposit, shown as
  `external_account_flow.last_auto_acknowledgement {amount_krw, observed_at_utc}`) when there is no coin
  delta or outflow, nothing locked, no open/reserved order, no emergency latch, a VERIFIED activation
  reference and no session held for another reason. It advances `sequence` on every active session, so a
  prepared Pause/Stop conflicts once: read again and retry. A later manual acknowledge returns
  `NO_KRW_DIFFERENCE`.
- Everything else needs the operator, including a deposit first seen in a day-rollover read, in an
  overdue-only read, or while any currency is locked (such as the owner's resting manual order).
- With no `RUNNING`, `PAUSED` or `NEEDS_RECONCILIATION` session on the account a divergent read is only
  recorded; admission and the send claim still refuse on the ledger, and the acknowledgement can go through
  a `STOPPED` session, which stays `STOPPED`.
- Read the difference from `account_risk.external_account_flow`: `unexplained` (`delta_krw`, `asset_deltas`,
  `differing_currencies`, `acknowledgeable`, `blocked_reasons`) and `adjusted_reference_equity_krw`
  (activation reference plus acknowledged flows: the basis of the activation loss limit). Acknowledge only
  when `acknowledgeable` is true; otherwise report `blocked_reasons`.
- Inflows may be acknowledged over `LOCAL_TRADING_READ_AND_CONTROL` (MCP `control`) or Desktop with
  `automation_session_write` `acknowledge_account_flow`:
  pass the shown `delta_krw` as `expected_delta_krw` (`0` when only coins differ), every shown
  `asset_deltas` entry as `expected_asset_deltas`, and `confirmation: "ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW"`.
  The backend re-reads the account and refuses a mismatch, an unnamed coin difference, a claimed coin
  shortfall (`NON_KRW_POSITION_SHORTFALL`), open/reserved orders, the latch or an unverified reference.
- Afterwards every fenced or running session becomes `PAUSED` with no reason, never `RUNNING`
  (`account_flow_acknowledgement.affected_sessions`); a paused session keeps only its hard stop, so resume
  explicitly with the owner's go. **Never acknowledge a flow on the user's behalf.**

## Human-only (desktop) actions

Never served over MCP or the CLI; tell the owner:
- turning `LIVE SEND` ON (`live_order_control(action="enable")`);
- relaxing `ENFORCE_LIVE_APPROVAL` to `OBSERVE_LEGACY`;
- acknowledging an outflow (withdrawal, coins sold or sent out);
- clearing the emergency stop (`E-STOP`);
- releasing a `STOPPED` `LIVE` session's claim on coins sold by hand (shown later as
  `POSITION_RELEASED_UNPRICED`; the app never sells that quantity);
- raw order execute/test/cancel, manual baseline changes, Keychain API key changes,
  `realtime_private_restart` and `upbit_order_reconcile`.

The desktop app is a read-first monitoring and safety switchboard (`홈`, `전략 · 백테스트`, `모의투자`,
`실투자`, `서버 · 시스템`, `웹소켓`): pause/resume/stop, cancelling owned open orders, `LIVE SEND`
(default OFF) and `E-STOP`. AI agents author strategies, run backtests and start paper/live sessions.

## Protection monitoring (`02`)

Read `protection_availability` from `automation_session_query(action="dashboard")`: `status` (`READY` /
`NO_POSITION` / `BLOCKED` / `UNKNOWN`), `strategy_quantity`, `hard_stop_configured`, `blockers[]`.
`READY` means local stop-loss prerequisites hold, never a standing exchange order or fill guarantee.
On macOS, both the runtime service and the Desktop app automatically hold a `/usr/bin/caffeinate -i -s`
sleep/App-Nap guard while any active `LIVE` session holds a position (or pending/open order) and release
it once flat, and protective exits (`Ask`) always preempt normal entries and reads in the Upbit client
rate limiter. `protection_active` and `protection_availability` are computed for `RUNNING` only, so a paused or fenced
session reads inactive / `BLOCKED` (`SESSION_NOT_RUNNING`) although its hard stop is still judged. To catch
host power-off, sleep or isolation (`HEARTBEAT_EXPIRED`) run
`scripts/python/protection_watch.py --directory <0700-inbox> --session-id <id> --max-age-seconds <n> [--once]`
on an independent host or external watcher process that never opens the data root or holds tokens.

## Realtime feeds

`realtime_status` gives per-market and feed readiness; the private feed is shown only with a Trading MCP
role (`LOCAL_TRADING_READ` / `LOCAL_TRADING_READ_AND_CONTROL`) or Desktop, otherwise it reads `UNAVAILABLE`
with zero counters, which is not a disconnect. Paper
sessions and `LIVE` automation share one public WebSocket and one private connection (`myOrder`/`myAsset`).
Public `IDLE`/0 with no subscribed market is normal. Private `READY` means REST reconciliation and stream
recovery are ready, not sending ON or a `RUNNING` strategy.
- Both streams reconnect alone (500 ms doubling to 30 s, 0..25% jitter, no attempt cap) and show
  `retry {attempt, backoff_ms, next_retry_at_utc}`. An authentication failure (`failure_code`
  `AUTHENTICATION*`) is terminal `ERROR` without `retry`: report it; a human fixes the key or allowed IP
  and restarts the private lane from the desktop (one restart per 15 s, `RATE_LIMITED` otherwise). Do not
  ask for a restart on a transient disconnect.
- REST does history, closed-candle reconciliation, gap recovery and order sending. Never stream raw market
  data to an LLM or replace the strategy engine with LLM calls. A forming candle, Pong or connection count
  proves no decision readiness or fill. Details: [realtime feed guide](../../docs/mcp_guide/realtime-feeds.md).

## Review pointers

Review reads live in backcraft-results: `automation_session_query(action="period_review")` (`04`, for
sessions over the whole-session cap), `automation_session_query(action="trade_episodes")` (`06`,
`receipt_sequence` order, `UNKNOWN_INTRABAR_RESOLUTION` fail-closed MFE/MAE) and
`automation_session_query(action="daily_settlement")` (`07`, with the
`ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY` boundary; receipts import through CLI
`daily_debrief_receipt`). Paper recovery separates unconfirmed `FEED_GAP` from verified exchange absence
(`PROVIDER_GAP`). Shared-capital `execution_constraints` and walk-forward provenance follow
backcraft-research. Contract: [trading control and history guide](../../docs/mcp_guide/live-trading-mcp.md).

## Updates and stored reasons

- Skill update, server restart, and client reconnect are separate steps. Because `backcraft mcp-stdio`
  discovers the current `<data-root>/.mcp-endpoint.json` on startup, a server restart rotates loopback tokens
  and simply requires restarting the stdio bridge process. Never repeat `disable`, `pause`, or `resume` just
  to verify reads. A new skill does not mean a migrated server: check `source_digest`; an old server may
  lack new fields.
- Buy/no-buy reasons come only from stored `recorded_decision` (`automation_session_query(action="decision")`
  or CLI [paper_review_query](../cli_skill_guide/paper_review_query.md)); an absent trace is `NOT_CAPTURED`. Never
  recompute past reasons from current indicators. Contract:
  [recorded decisions](../../docs/mcp_guide/recorded-decisions-and-input-lifetime-2026-10-24.md).

## Report

State the lane used per step, the grant read from `realtime_status.caller.private_api`, `source_digest`,
each write with its `request_id` and confirmed readback, anything left unknown, and any human-only step the
owner must take.
