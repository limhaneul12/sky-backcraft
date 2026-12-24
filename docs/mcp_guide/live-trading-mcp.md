# MCP trading control and history

This interface controls the existing strategy automation runner over loopback
(`127.0.0.1`) only. When `--trading-mcp` is enabled (with Upbit API keys
connected), `backcraft mcp-serve` publishes an atomic `0600` descriptor
`<data-root>/.mcp-endpoint.json` (`backcraft-mcp-endpoint-v1`) holding two
distinct per-process 64-hex bearer tokens: `read_token` (`LOCAL_TRADING_READ`)
and `control_token` (`LOCAL_TRADING_READ_AND_CONTROL`). Local shell-capable
agents (Codex, Gemini, Claude, and other local MCP clients) connect via
`backcraft mcp-stdio --role <read|control> [--data-root <dir>]`.

## Capabilities and activation

The native app launches `mcp-serve --live-order-control` whenever Upbit Keychain
API keys are connected, and adds `--trading-mcp` when **로컬 Trading MCP 노출**
is enabled. Missing Upbit credentials fail startup when `--trading-mcp` is
requested; there is no mock fallback. Credentials remain on the Rust host.

On macOS, stop the server, then use **서버 · 시스템 → Upbit API 키 연결** to
open the native Keychain dialog. The desktop helper delivers the desktop bearer
token and optional Upbit API key frame over a single private stdin pipe at
startup and ignores CLI credential sources. No API key management command is
available over HTTP or MCP.

Local loopback Trading MCP separates read and control roles per process:

- `read_token` (`backcraft mcp-stdio --role read`, `LOCAL_TRADING_READ`):
  permits private feed telemetry, account/order reads, `live_status`,
  `portfolio_overview`, `automation_session_query`, and control
  `status`/`request` readback. Mutating writes are refused with
  `INSUFFICIENT_PERMISSIONS`.
- `control_token` (`backcraft mcp-stdio --role control`,
  `LOCAL_TRADING_READ_AND_CONTROL`): permits all reads plus session, adoption,
  capital, `trading_control` writes, and `live_order_control(action="disable")`.
- **Enabling `LIVE SEND` (`live_order_control(action="enable")`) is strictly
  Desktop-only**: off-Desktop MCP `control` calls to `enable` are refused by the
  server (`OWNER_DESKTOP`). Connecting via `mcp-stdio` never turns `LIVE SEND`
  ON.
- Both loopback tokens rotate on every process restart, and `.mcp-endpoint.json`
  is removed on clean shutdown. Browser OAuth 2.1 / DCR (`--oauth`,
  `oauth-clients.json`, `BACKCRAFT_OAUTH_OWNER_CODE`) and Cloudflare Tunnel
  (`--public-url`, `--allow-host`, `--allow-network-bind`) have been removed.
- Never put trading tokens, `.mcp-endpoint.json` contents, or Upbit API keys
  into chat logs or handoff artifacts.

Without `--trading-mcp`, Local `/mcp` is tokenless and lists `realtime_status`
only (`caller.private_api = UNAVAILABLE_ON_THIS_EXPOSURE`). Verify the active
connection role by reading `realtime_status.caller.private_api` (`lab_status` is
CLI-only and describes only the CLI lane). The separate server
`live_trading_enabled` value is never evidence of the caller's role.

Managed LIVE order effects require the operator capability `--live-order-control`.
The shared send switch starts OFF on every process start and can only be enabled
by the owner on the Desktop app; it is never saved as an ON preference. MCP
`control` clients may query `status`/`request` and trigger emergency `disable`
without restarting the server. Standalone servers without `--live-order-control`
remain hard OFF (the legacy `--allow-live-orders` flag and raw
`upbit_order_execute`/`upbit_order_cancel` MCP tools have been retired).
A valid grant, durable trading admission,
frozen strategy, live account identity, fresh market/balance evidence and risk
checks must all pass. A tool appearing in the catalog proves none of these. The compatibility catalog
may advertise tools whose handlers reject this caller; per-request authorization
is authoritative. The public order-preview calculator uses caller-supplied values
only, reads no account/provider data and grants no order capability. It remains
a research calculation.
On process restart, persisted RUNNING account-wide admission (`trading_control`)
is durably paused before the coordinator starts. Re-authorize and explicitly
resume that admission; recovery GETs do not themselves authorize new orders. The
saved activation reference survives. Individual sessions that were RUNNING enter
`NEEDS_RECONCILIATION` (`PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK`):
they replay missed finalized candles as recorded HOLD/warmup facts without
admitting orders, then return to RUNNING by themselves once account and order
readback is complete, balance and feed evidence is fresh, no order is unresolved
and no emergency latch is set. A LIVE session additionally requires unblocked
account-wide admission, an active live grant and no non-waivable account-flow
divergence, so after a restart it stays in reconciliation until admission is
explicitly resumed (loss-limit or unpriced non-session asset blocks alone do not
trap a session in restart recovery, while new entries remain blocked until they
clear). Sessions paused by the user stay paused.
This implementation was requested for mock verification; deployment and live
activation must be assessed separately from package/source verification.

## GUI and MCP order-sending switch

The private `live_order_control` tool owns the same switch the desktop shows as `LIVE SEND`.
Its typed [request](../../skill_backcraft/cli_skill_guide/schema/tools/live_order_control.json) and
[response](../../skill_backcraft/cli_skill_guide/schema/live-order-control-response.json) describe the wire contract.
`status` and `request` require `LOCAL_TRADING_READ` (or higher); `disable` requires
`LOCAL_TRADING_READ_AND_CONTROL` (`--role control`) or the trusted native Desktop connection;
**`enable` is strictly Desktop-only** (off-Desktop MCP calls to `enable` are refused).
Installing a package, running research, or connecting via `mcp-stdio` never activates sending.

In the desktop, `LIVE SEND` ON/OFF takes effect immediately and needs no settings
save. Saving an unchanged valid loopback configuration closes the settings view
without restarting the backend. Changing the loopback port or Trading MCP
exposure saves and restarts; that genuine restart resets sending OFF and rotates
the `.mcp-endpoint.json` loopback tokens. ON is never a saved preference.

1. Read `status`, including `live_order_control_available`, `boot_epoch`,
   `sequence`, `live_trading_enabled`, exchange mode and separate admission state.
   Unavailable/unknown is not proof that order sending is OFF.
2. An expressly requested enable uses a fresh `request_id`, the exact current
   `expected_epoch` and `expected_sequence`, and confirmation
   `ENABLE_LIVE_ORDER_SENDING`. Missing/stale confirmation or authorization fails
   closed. A disabled process capability cannot be enabled through this tool.
3. Disable closes new send admission and waits for existing send leases to drain
   before a successful acknowledgement. Orders already sent or with uncertain
   replies still require reconciliation; the operation never cancels or liquidates.
   Pending decisions and proven never-sent RESERVED requests belonging to LIVE sessions are locally rejected and their local
   reservations released, with an audit reason. Re-enabling does not replay them.
   An uncertain/open provider order is retained for reconciliation, not silently
   rejected or resubmitted.
   An evaluation already in progress when the switch changes retains its candle,
   original judgment and evaluator checkpoint, but a BUY/SELL from that old switch
   generation is recorded as rejected in the same transaction. It is never left
   pending for a later ON to replay.
4. Verify the typed receipt and then read fresh `status`. On a lost reply, use
   `request` with the original ID; do not invent a new ID or infer success from a
   timeout. A prior-boot receipt is history, never permission to restore ON.

Turning the switch ON alone does not start/resume strategy sessions or clear an
emergency stop. Frozen policy, risk limits, fresh evidence, global trading
admission and session lifecycle checks still apply. GUI and MCP changes share one
server authority; do not cache a frontend boolean as financial truth. MCP control
works while the desktop window is closed, provided the host app/helper server
remains running. Quitting the host also stops its MCP server. On restart
the managed switch is OFF and persisted global RUNNING admission is paused.

The GUI enable confirmation describes actual order permission; canceling sends
no enable request. OFF and unknown/readback failure remain distinct. Tests must
use an isolated MOCK client or fixture, not the operating account.

## Lifecycle

Read the current schema and status before writing. Use `trading_control` status
for the durable admission sequence. Start/resume admission requires explicit
control authorization. `automation_session_write` provides `start`, `pause`,
`resume`, `set_window`, `tactical_order`, `acknowledge_account_flow`, and terminal `stop` under
loopback Trading MCP `--role control` (`LOCAL_TRADING_READ_AND_CONTROL`; order
cancellation and manual baseline changes remain Desktop-only). **`MOCK` mode
start and resume via `automation_session_write`
are retired** — `automation_session_write` starts real-account `LIVE` sessions
only (real-time simulated/paper trading uses CLI or Desktop
`paper_session_write` and `paper_review_query`; historical `MOCK` sessions may
only be inspected, stopped, or deleted). Use the frozen `policy_ref`, explicit
`mode: "LIVE"`, and preserve returned session identity and sequence.

### Active window (`set_window`)

`automation_session_write(action="start")` accepts optional `active_from` and
`active_until` bounds, and `automation_session_write(action="set_window")`
updates the active window on any non-`STOPPED` session (`RUNNING` or `PAUSED`)
with `request_id`, `session_id`, `expected_sequence` CAS, and optional
`active_from` / `active_until`:

- **Both-boundary replacement**: Every `set_window` call replaces **both**
  `active_from` and `active_until` together. Omitting a field or passing `null`
  clears that boundary (making it unbounded). `set_window` never starts,
  resumes, or stops a session by itself.
- **Whole-second UTC timestamps**: `active_from` and `active_until` must be
  whole-second UTC RFC3339 timestamps (`:SSZ`, zero subseconds; fractional
  seconds are rejected). When both are set, `active_from < active_until` is
  required; whenever `active_until` is set, `active_until > now` (strictly in
  the future) is required.
- **Hard stop-loss requirement**: Setting either `active_from` or `active_until`
  to a non-null timestamp requires `risk.hard_stop_loss_bps` (`1..=10_000`) on
  the session (the session's stored risk on `set_window`), because past the
  window only the hard stop-loss can exit a held position. Clearing both bounds
  (`active_from` and `active_until` both omitted/`null`) does not require
  `hard_stop_loss_bps`.
- **Behavior outside `[active_from, active_until)`**: A decision candle closing
  outside `[active_from, active_until)` holds the current weight with reason
  `OUTSIDE_ACTIVE_WINDOW` (blocking both new buy entries and strategy-signal
  exits such as time exit and take-profit), while hard stop-loss
  (`hard_stop_loss_bps`) protection continues to be judged and risk-reducing
  stop-loss exits still execute. Buy intent admission and send-claim recheck
  both the decision candle close and `now`: any buy outside `[active_from, active_until)`
  (including a reserved buy once `now >= active_until`) is rejected/released
  with `OUTSIDE_ACTIVE_WINDOW` and never sent; risk-reducing exits are never
  held back by the window.
- **Post-expiry (`now >= active_until`)**: Once the decision cursor reaches
  `active_until`, a `RUNNING` session with **no held position**, no pending
  intent, and no unresolved order (confirmed by a fresh account balance read) is
  stopped cleanly through `Stop` (request ID derived from session and sequence).
  A `RUNNING` session **holding a position** stays `RUNNING` (never force-sold),
  blocks new buy entries (`OUTSIDE_ACTIVE_WINDOW`), and keeps hard stop-loss
  protection and risk-reducing exits active to protect the held position, so the
  window is not a way to force-liquidate before an announcement. Before
  `active_from`, a flat session is not stopped. A pending `set_window` whose
  `active_until` lapsed while the app was down is rejected at startup recovery
  and does not block startup. Use `set_window` (not `stop` and a new `start`) to
  give a holding session more strategy time, because stopping it disables its
  stop-loss. The window is stored per session (table
  `automation_session_windows`), outside the shared `risk`.

Pause and stop prevent new strategy submissions. They do not liquidate assets
or cancel existing exchange orders; pending orders still require reconciliation.
Turning the send switch OFF is the same: positions and exchange orders are left
as they are. Stop-loss protection (`hard_stop_loss_bps`, plus optional ratcheting `trailing_stop_bps`,
`breakeven_trigger_bps`, and `breakeven_offset_bps`) is judged by the server both intrabar on
live public WebSocket `orderbook` best-bid / `trade` ticks (without mutating the finalized
candle cursor) and on each finalized decision candle's low and close; no stop order rests at
the exchange. Protective exits (`Ask`) preempt normal `Bid` orders and reads in the Upbit
client rate limiter, and on macOS the runtime and Desktop app hold a `/usr/bin/caffeinate -i -s`
sleep/App-Nap guard while any active `LIVE` session holds a position or open/reserved order.
A RUNNING LIVE session judges protection continuously.
See "Hard stop while paused or fenced" below for the paused and fenced states
that keep it; every other non-RUNNING state, a stopped session and sending OFF
have no stop protection. A paused session still saves each finalized candle (as
HOLD `SESSION_PAUSED`) so it can be resumed; missed signals are never replayed.
A stopped session is terminal; create a new identity for a later session.

### Hard stop while paused or fenced

The hard stop keeps running, as its own order class
(`admission_class: "PROTECTIVE_EXIT_UNDER_FENCE"` in the order event, the
decision evaluation carries `protective_exit_under_fence` with its
`fence_reason`), for a LIVE session in exactly these shapes:

- `NEEDS_RECONCILIATION` with `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION` (the
  account read differs from the ledger, see "External deposits, withdrawals and
  coin trades");
- `PAUSED` with that same recovery reason (paused while fenced; Pause keeps the
  reason);
- `PAUSED` with no recovery reason: an explicit Pause keeps the stop. To place
  no orders at all, use Stop, the emergency latch or the sending switch.

Not protected: any other recovery reason, such as an order-readback or restart
reason (`ORDER_READBACK_REQUIRED`,
`PROCESS_RESTART_REQUIRES_ACCOUNT_AND_ORDER_READBACK`; an own order's venue
state is unknown) or a candle-gap reason, and `STOPPED`, `FAULTED`,
`BLOCKED_APPROVAL` and MOCK sessions. The protection projections are computed for
RUNNING only: in this scope `protection_active` reads `false` and
`protection_availability` reads `BLOCKED` with `SESSION_NOT_RUNNING` even though
the hard stop is judged.

In that scope the stop fires only after a breach on a fresh finalized bar (one
within `max_feed_age_seconds` of now). It is a market sell of the session's own
coins only and never a buy. It is never blocked or delayed by the orderbook
guards, and it waives the loss-value reasons an ordinary exit waives. Entries
and strategy exits stay refused, and the fence or pause is neither cleared nor
advanced. It is still refused under the emergency latch, with sending OFF,
with an inactive live grant, with an unresolved own order, with a stale balance
read or a stale feed, and when the exchange holds fewer of the coin than the
fill ledger expects (a shortfall may be an own sell fill the ledger missed). A
stale current mark (`LIVE_ACTIVATION_CURRENT_MARK_NOT_FRESH`) does not refuse
it: that reason values every coin on the account from session candles only, so
a coin the owner holds, or dust, with no session on its market would block the
stop for good. This reverses the owner rule of 2026-12-16 that freshness is
never waived for the stop; the stop's own bar, feed and account-read freshness
are still checked. When the position facts cannot be read because the latest
account read lags the ledger (`BLOCKED_EVIDENCE` or `CONFLICT`, also under the
account-flow fence, where no periodic read is taken), the stop takes exactly one
fresh ordinary account read and reads the facts again; what still fails then,
a true coin shortfall included, holds for that bar. A surplus is the owner's own and is never sold: the stop sells
only the session's quantity. A protective intent or reserved order left when the
session leaves that scope for a non-RUNNING state is rejected with
`PROTECTIVE_EXIT_STRANDED_AFTER_FENCE_CLEARED`; one left when the fence clears
to PAUSED stays in scope and is still sent. Any other reserved order, buy or
sell, of a session that is not `RUNNING` can neither be sent nor claimed: the
next pass rejects it with `SESSION_FENCED_BEFORE_SEND`, so that it does not hold
up the order recovery of the account's other sessions.
`trading_control` emergency stop latches admission for all sessions. The latch
is one row per database, not per account, and survives a restart. It does not
cancel open exchange orders (live cancellation is unsupported), does not move
session states, and does not sell held positions; every later order claim is
refused, protective stop-loss sells included, and an account-flow
acknowledgement is refused while latched. A position held at that moment has to
be handled at the exchange by hand. When the halt only has to be temporary,
prefer a session pause, which keeps the hard stop. A trading-control pause or
sending OFF refuses every order, the stop included, like the latch does, so do
not leave a position held under them for long.

Only the operator can clear the latch, and only from the desktop app (emergency
stop dialog, "긴급 정지 해제…"); no MCP tool, local token or CLI command clears
it. The clear needs a reason and the current control sequence and is refused
when the latch is not set (`EMERGENCY_NOT_LATCHED`), when a LIVE order is
unresolved, reserved or pending (`OPEN_OR_RESERVED_ORDERS`), or on a stale
sequence (`TRADING_CONTROL_SEQUENCE_CONFLICT`). In one transaction it clears
the latch, leaves trading control PAUSED and live order sending OFF, and writes
a receipt. Nothing trades until the operator separately resumes trading control
and enables sending.

Any trade made on the exchange account outside the app (selling the held coin,
buying it, or buying another coin) is an account-wide divergence that fences
every LIVE session on the account. It clears if a later read matches the ledger
again, or by acknowledging the difference (see "External deposits, withdrawals
and coin trades" below). Reuse exact
request IDs for durable readback after a lost reply, never blindly resend with
a new ID. Sequence conflicts require a fresh query and deliberate new command.

The MCP `start` request already fixes `policy_ref` (policy ID, revision ID and
definition digest), `market`, `decision_interval`, explicit `mode`, and the complete
`risk` object. Risk includes per-order notional, daily notional, maximum asset
exposure, daily/explicit activation loss limit, concurrent/per-interval order
limits, and balance/feed age limits. These values are frozen in the session and
returned by `get`; no limit is silently supplied by the plugin. Editing the policy
head does not change a running session's frozen revision or risk settings.

A LIVE start while the account-wide trading-control grant is inactive (stopped,
order admission blocked or emergency latched) is refused with
`BLOCKED_EVIDENCE: LIVE_GRANT_INACTIVE` and creates no session row (the message
says no session was created). A start while the server's start-up execution
policy disables live trading (`LIVE_TRADING_DISABLED`) still records a
`BLOCKED_APPROVAL` session that never runs; the desktop shows such rows, old
ones included, as "시작되지 않음". The older instruction to recall capital
from a `BLOCKED_APPROVAL` stub applies only to old rows.

Capital allocation: a LIVE session with no bound, valid capital allocation never
buys. A BUY is refused with `CAPITAL_ALLOCATION_REQUIRED` at admission and again
at the send claim. The session may still sell, but only its own coins: a LIVE
sell is capped at the session's own net fills, and a larger sell is refused with
`MANUAL_HOLDING_PROTECTED` (the rest is the owner's holding). Its hard stop runs
as usual. Strategy exits are sized to the session's own releasable quantity,
never to the account's whole balance of the coin.

A new LIVE session never takes over an older session's position. LIVE sells and
the hard stop are limited to the session's own fills, and the coins of a
STOPPED, FAULTED or `BLOCKED_APPROVAL` session have no stop. A LIVE `start` is
therefore refused while such a LIVE session of the same account and market
still holds releasable coins:
`CONFLICT: LIVE_MARKET_HELD_BY_STOPPED_SESSION: session <id> still holds <qty>
<BASE> on <market>; release the stopped session's position record (desktop,
보유 기록 해제) or sell the coins on Upbit first`. Sell the coins on Upbit, or
release that session's position record from the desktop app (a release takes a
STOPPED session only, so stop a FAULTED holder first), then start again. A
holder with nothing left never blocks.

A LIVE `start` is refused unless `risk` sets all four exit guarantees:
`hard_stop_loss_bps` (the strategy's own stop), `max_orderbook_age_seconds`,
`max_spread_bps` and `max_estimated_slippage_bps`. The owner-approved values for
the last three are 5 seconds, 30 bps and 30 bps; the server never fills them in.
With the guard set, every entry is also sized for its exit: a BUY is refused
when the current bid side could not take the whole position after it within the
same spread, slippage and age bounds (`EXIT_ESTIMATE_*`, for example
`EXIT_ESTIMATE_ORDERBOOK_SLIPPAGE_EXCEEDED`), because the hard stop sells into
the bids with no guard. When a reserved LIVE BUY is sent in a later cycle, the
orderbook guard and, if set, the `block_warning_market_entries` block are
evaluated again against current state, and on failure the reservation is released
and nothing is sent. A session started before this rule whose frozen risk
lacks any of the four fields is exit-only: every BUY is refused with
`LIVE_ENTRY_EXIT_GUARANTEE_MISSING` at admission and again at the send claim,
while its sells and its hard stop are still admitted. All active sessions on
one account must share one frozen risk policy, so a new Start whose risk differs
from a RUNNING, PAUSED or `NEEDS_RECONCILIATION` session on the account is
refused with a message that names the blocking session; stop that session
first. A strategy adoption approval
registered without `hard_stop_loss_bps` cannot match such a start (the session's
stop must equal the approval's), so register a new approval with the stop and
the guard ceilings.

An order that was claimed for sending ends in one of these ways:

- It provably never left the process (emergency latch, trading pause, LIVE
  policy, sending switch or private readiness closed after the claim, wrong venue
  account, local throttle, provider block, signing or parameter failure). It
  becomes `REJECTED` at once, its reservation is released, and the
  `INTENT_REJECTED` event names the cause.
- Upbit refused it: a 4xx answer whose body carries an Upbit `error.name`. It
  becomes `REJECTED` with `VENUE_REJECTED:<error.name>`. An error about the
  identifier itself, a 408 and a 409 are not taken as a refusal.
- Anything else (no answer, 408, 409, 5xx, a body that does not parse) is unknown:
  `SUBMITTED_UNKNOWN`, then `NEEDS_RECONCILIATION`. The server only looks the order
  up and never sends it again.

When Upbit acknowledges the order with a 201 whose body can be parsed and names this
order's market, side and type, its exchange order ID is recorded; the body may leave
the identifier out, but must not name another one. A 201 whose body cannot be parsed
records nothing: that order stays unknown and can be released as below. An exchange
order ID in a lookup answer that cannot be booked is recorded too. Fills and fees come
only from a lookup.

An order with a recorded exchange order ID is never released as "not found". When the
lookup by identifier answers "not found", the server looks it up by that ID and books
what it finds. If that also answers "not found", the order stays held, and it keeps
blocking other orders on the account until a lookup finds it.

An unknown order is released when the identifier lookup answers "not found" at least
120 seconds after its first "not found" answer, and no fill, exchange order ID or
private-stream event of that order is on record. It becomes `CANCELLED` with
`VENUE_ORDER_NOT_FOUND_RELEASED`, its reservation is released, and
`ORDER_READBACK_REQUIRED` then clears by the usual recovery. A lookup that fails
never releases an order. If a released order, or one Upbit refused, appears at the
exchange later, it is booked like any other: its fills are recorded once, and an
order that is still open holds its reservation again. One case is not booked
automatically: the released order closes at the exchange while the private stream is
down, and it was created before the time the last closed-order scan had reached. The
next account read then differs from the ledger and fences the session. This reverses
the earlier rule that a "not found" answer never releases an order (owner decision
2026-12-22).

While one order of the account is unknown, new BUYs on that account are refused. A
SELL is reserved instead, waits, and is sent once when the unknown order is
settled. A `RUNNING` session's SELL, reserved or only decided, also waits instead of
being rejected when the account snapshot was taken before the latest fill or its fee
was booked; the next account read lets it go out.
`max_open_orders` does not hold back a risk-reducing SELL, so a stop gets out even
with a limit of 1.

While a `RUNNING` session's reserved SELL stays unsent, for example behind closed
private readiness, the session goes on saving every finalized candle, the newest
included, as a `HOLD` with `recovery_disposition: "RESERVED_EXIT_AWAITING_SEND"`. It
decides nothing new on those bars and does not judge them again later, but it keeps
their lowest low: if the SELL ends without selling, the hard stop is judged against
that low on the next decided bar. The SELL is sent once, when readiness is
open and the other send checks pass. A gap in the candles does not fence the session
while the SELL waits; the candles after it are saved once the SELL is gone. The wait
ends without a sale when:

- no candle could be saved for longer than `max_feed_age_seconds`, because the feed
  is down or a gap stands in the way (the send would be refused then anyway);
- the session leaves `RUNNING`: paused, stopped, or fenced, an account-flow fence
  included;
- the final check before sending refuses it for a reason other than closed private
  readiness, another unknown order or an account snapshot taken before the latest
  fill or its fee was booked;
- LIVE sending is switched off, or the emergency latch or a trading pause is set.

A SELL that is rejected before it is sent, or refused by Upbit, is not retried, a
hard-stop SELL included. The low that breached the stop is used up by it: only the
lows of later bars, those saved during the wait included, can breach the stop again.

One case still holds the candles: a SELL that is decided but not yet reserved when
private readiness closes, or while it waits for that newer account read. The session
then saves no candle until the SELL is reserved, or until the decision is older than `max_feed_age_seconds`
and is rejected with `FEED_STALE`.

While its reserved BUY stays unsent the session saves no candle. The BUY is released
once the feed is older than `max_feed_age_seconds`, or once 167 bars have closed
since the session's last saved candle (counted in the shortest interval the policy
reads).

A release for feed age or for the bar bound stores the reason
`BLOCKED_EVIDENCE: finalized feed became stale before send` in the `INTENT_REJECTED`
event. After a release the
session can judge its hard stop again only if it can still read every bar since its
last saved candle. With more than 199 bars due it enters `NEEDS_RECONCILIATION` with
`CANDLE_BACKLOG_EXCEEDS_FEED_PAGE`; if the policy also reads another interval or
market and that source is more than 199 of its own bars behind,
`SOURCE_COVERAGE_GAP: ...` is recorded instead. Either way its coins then have no
stop. A stop breach on the released sell's own bar is not sold again if the price
has since recovered. After a process restart LIVE sending is off, and turning it
back on first rejects every reserved LIVE order with `LIVE_ORDER_SENDING_DISABLED`.

Order sizing: a BUY's budget is `target_weight * equity - held value`, where
`equity` is the smaller of the account's equity and the session's capital
allocation. The held weight the decision compares with the target uses the same
base (capped at one), so a KRW deposit neither buys more nor trims a held
position. The budget is then lowered
when necessary so that budget plus the upfront bid fee fits the account's free
KRW minus quote already reserved by unsent buys (whole KRW, never raised). A
full-weight target on a cash-only account therefore spends `cash / (1 + fee)`,
as the backtest engine's cash cap does. `max_order_notional_krw` is a hard limit,
not a sizing input: a planned order above it is rejected, never clipped, so a
full-weight target requires a per-order limit at least that large. The venue
minimum, daily notional, exposure and loss limits are checked unchanged; a
fitted BUY below the venue minimum is rejected and reserves nothing.

Sizing differs from the backtest engine for partial targets. Live sizing
spends `t·E − pos` (target weight times equity, minus held value) and only
lowers it when that plus the fee does not fit free cash. The backtest sizes
`(t·E − pos) / (1 + t·fee)`, so the backtest buys slightly less than live for
the same partial target; both agree at a full-weight cash-only target.

Risk-reducing exits. A strategy SELL is risk-reducing when it is a sell of the
session's own market whose volume fits the free base balance minus base already
reserved by other unsent sells. Only such orders are waived from the limits
that exist to stop new risk; every other order, and every BUY, is checked as
before. Waived orders are still counted: their notional and realised result
enter daily notional and loss accounting unchanged.

| Limit | New risk (BUY, other SELL) | Risk-reducing SELL |
| --- | --- | --- |
| Emergency latch, send switch, session state, live grant | applies | applies |
| Balance and feed age | applies | applies |
| Venue minimum and order bounds | applies | applies |
| `max_open_orders` | applies | waived |
| `max_orders_per_interval` | applies | waived |
| `max_order_notional_krw` | applies | waived |
| `max_daily_notional_krw` | applies | waived |
| `max_asset_exposure_krw` | applies | waived |
| Daily / activation loss limit, unknown or blocked loss reference | applies | waived |

The waiver is judged twice, at admission and again when the send is claimed,
against the balances then current, in MOCK and LIVE alike. So a stop-loss exit
is sent after the loss limit has tripped, while a later entry signal is still
refused. A LIVE account needs a durable balance anchor (its activation reference
or an earlier day baseline) before any order, exit included, passes the balance
ledger check. The one order admitted outside RUNNING is the hard stop in its
paused or fenced scope ("Hard stop while paused or fenced"); every other row of
the table still applies to it.

Recommended settings for an m1 session:

- `max_orders_per_interval`: applies to entries and non-reducing orders only;
  risk-reducing exits and hard stops are exempt alongside `max_open_orders`, so an
  entry and its stop-loss exit in the same interval are never blocked by this limit.
- `activation_loss_limit_krw` is required for a LIVE session to enter at all:
  without it the UTC-day baseline is the loss basis, and a LIVE day-start
  baseline stays blocked without provider as-of evidence (exits are still
  admitted).
- Exits count toward `max_daily_notional_krw`: a round trip uses about twice
  the order size.
- Order counts and daily notional are account-wide: run one session per
  account, or the sessions consume each other's budget.

After a refused stop exit (for example while `LIVE SEND` is off or balance/feed is
stale) the next bar evaluates it again, but the stop fires only while that bar's
low or close is still at or below the trigger; a recovered price leaves the
position held.

### Missing finalized candles

Decision candles are processed strictly in order. A candle that does not open
at the session's last finalized close is a gap, judged only from durable
provider-absence evidence, the same evidence paper sessions use:

- Every missing open time is covered by a confirmed provider-absence proof (two
  independent reads, neither contradicted): the absent minutes are stepped over.
  No decision is made for a bar that never existed; indicators, held-bar counts
  and stop-loss/exit rules are evaluated on the next real bar. The candle event
  records the consumed `provider_absence_proof_ids`.
- Only one read so far: the session waits, RUNNING with its cursor unchanged,
  and retries; it never skips. When the session first sees the gap it records
  one `RECOVERY_BLOCKED` event for it with reason
  `AWAITING_PROVIDER_ABSENCE_CONFIRMATION` (fields `market`, `gap_start_utc`,
  `blocked_candle_open_utc`, `blocked_candle_close_utc`,
  `recovery_after_seconds_past_wait_start`), shown in the decision explanation
  and the session events, and the server logs one warning
  (`automation_awaiting_provider_absence_confirmation`). The wait is bounded:
  it starts at that event (never earlier than the blocked candle's close; a
  restart keeps it) and, once it has lasted longer than
  `max_feed_age_seconds`, the session enters `NEEDS_RECONCILIATION` with
  `PROVIDER_ABSENCE_CONFIRMATION_TIMEOUT`. A gap first seen long after its
  close (after a restart, sleep or a stalled feed) therefore still gets the full
  wait; such a bar is never traded on. The confirming second read comes from
  the realtime feed's tip re-read about a second after the first, while the feed
  withholds the page; a pending read older than 30 s is replaced rather than
  confirmed.
- No evidence, or a contradicted proof: the session enters
  `NEEDS_RECONCILIATION` with `MISSING_FINALIZED_CANDLE_GAP` (or
  `FIRST_POST_START_CANDLE_MISSING`). If a proof the session already stepped
  over is contradicted later, the session stops with
  `PROVIDER_ABSENCE_PROOF_CONTRADICTED` on its next scheduler pass, even when
  the market-data feed is failing and no candle arrives. That check runs once
  per pass before pending orders, and the send claim of every entry repeats it
  in the transaction that claims the order, so a contradiction recorded in
  between still stops the buy: a reserved entry is rejected with the reason and
  its reservation released. A reserved exit is still sent. While one remains
  the session stays `RUNNING`, makes no new decision, and records one
  `RECOVERY_BLOCKED` event (`stage: RESERVED_EXITS_BEFORE_RECOVERY`, the
  reason, and the reserved exit identifiers); it enters recovery once no
  reserved exit remains. Unlike an ordinary waiting SELL, it saves no candle in
  this state. An exit that stays reserved (for example, behind a
  private-account recovery fence that does not lift) keeps the session there
  until it clears, the operator acts, or the session's feed is older than
  `max_feed_age_seconds`, when the exit is released unsent. A claim
  refused for any other reason rejects the exit, and the session then enters
  recovery.
- Downtime longer than one 199-candle page: more slots fell due since the
  cursor than one page holds, and the newest page holds only real candles
  after the cursor, so the session enters `NEEDS_RECONCILIATION` with
  `CANDLE_BACKLOG_EXCEEDS_FEED_PAGE` (about 3.3 hours on m1). A shorter
  unexplained gap is always `MISSING_FINALIZED_CANDLE_GAP`.
- Evidence that cannot be trusted stops the session with a named reason:
  `PROVIDER_ABSENCE_EVIDENCE_CORRUPT` (a proof or its raw reads fail their
  digests or no longer verify), `PROVIDER_ABSENCE_EVIDENCE_OVER_LIMIT` (more
  than 256 consumed proofs in one session, or a proof read past its resource
  bound), `PROVIDER_ABSENCE_EVIDENCE_FUTURE_DATED` (a proof read after the
  decision time). Every scheduler pass and every candle checks that each
  consumed proof is still present, matches its recorded digest and is
  uncontradicted; whenever a gap is judged, consumed proofs are also
  re-verified from their raw provider reads.

Long confirmed absences (exchange maintenance) are read through the newest
199-candle page. The feed-age limit still applies: the first real bar after the
absence is evaluated only if it is the newest available bar and no older than
`max_feed_age_seconds`; otherwise it is recorded as a `FEED_STALE` HOLD and the
next fresh bar is evaluated. Bars read only as catch-up still count toward
held-bar exits, and their lows are kept: if one breached the stop-loss, the
first fresh bar exits (`hard_stop_loss_breached.catch_up_low` in its
evaluation).

Residual risk: an absence is confirmed by two provider reads 1 to 30 seconds
apart. A minute that the provider publishes only after both reads is stepped
over as absent; a later read that shows it then stops the session with
`PROVIDER_ABSENCE_PROOF_CONTRADICTED`, but the decision already made without
that minute stands. Sessions already stopped in
`MISSING_FINALIZED_CANDLE_GAP` are not migrated and cannot be resumed. Their
coins have no stop, and a new session does not take them over: while such a
session still holds coins, a LIVE start on that market is refused with
`LIVE_MARKET_HELD_BY_STOPPED_SESSION`. Sell the coins on Upbit or release the
stopped session's position record from the desktop app, then start a new
session.

Raw order tests are not offered on any lane and manual baseline mutation remains Desktop-only;
a local Trading MCP control token does not authorize these tools. Ad-hoc raw order
execution/cancellation MCP tools have been removed in favor of audited strategy
session lifecycle (`automation_session_write`).

### Desktop strategy controls

The desktop `실투자` workspace supervises `LIVE` automation sessions; it does not
create or start them. An AI agent starts a session through
`automation_session_write(start)` with an immutable policy revision, market,
decision interval and every required risk limit (`MOCK` session creation and
resume are retired; real-time simulated runs use `paper_session_write` /
`paper_review_query`, while historical `MOCK` sessions remain inspectable and
stoppable). A LIVE session may explicitly select the optional
loss-since-activation limit described below. Empty fields are never filled with
suggested amounts.

When account-wide strategy admission is STANDBY or PAUSED, the workspace's
"거래 제어" block offers a separate reviewed account permit (`trading_control` start or resume with fresh
sequence CAS). This requires the authenticated native Desktop capability and
the independent send policy. It does not create a session or change the sender.
The review explains that existing running sessions can act after admission is
permitted. Emergency latches are not cleared by this control (the emergency
stop dialog has its own clear). Verify the receipt
and current RUNNING state before a LIVE session is started.
An uncertain permit is never resent automatically; refresh reads current state
and sequence while preserving the uncertainty of the original request.

The selected session provides pause, resume and terminal stop using the same
`automation_session_write` requests as MCP. Button availability follows fresh
server capabilities; LIVE pause/stop remain available when order sending is OFF
if the server allows them. Missing or stale account/capability data does not
authorize a new action. Start/resume do not toggle the separate send switch or
clear an emergency latch.

The desktop client binds replies and saved pending commands to mode, session,
account identity, frozen policy/risk and sequence as applicable. A lost reply is
queried by its original request ID instead of resubmitting the command. Existing
MOCK pending commands cannot silently become LIVE. LIVE loss reporting uses the
server's `effective_loss` and `activation_reference` when applicable, rather than
claiming that a missing midnight baseline is known or treating unknown loss as 0.

## Explicit loss basis

The legacy `max_daily_loss_krw` guard retains its strict UTC-day-start reference
requirements. It is blocked when the provider cannot prove that reference.
For LIVE operation, a policy may explicitly select `activation_loss_limit_krw`
instead. This is a loss-since-activation guard, not calendar-day P&L. It is not
supported for MOCK sessions. Read `effective_loss` and the separate
`activation_reference`; a verified activation reference does not certify the
legacy day-start baseline.

The server captures the first eligible current account snapshot and persists
one immutable account reference. Pause/resume, process restart, a new session
and a new UTC day do not reset it. No reset API is provided. Exact balances,
identity, local observation time and valuation provenance are retained; provider
midnight timestamps are never invented. Unsupported or stale valuations,
unexplained balance changes such as external deposits/manual trades, uncertain
orders or account mismatch block trading. Independent daily notional/order
counters still apply. Set policy limits deliberately; this interface does not
recommend a monetary threshold.

This choice follows the explicit starting-reference approach in
[QuantConnect LEAN](https://raw.githubusercontent.com/QuantConnect/Lean/master/Algorithm.Framework/Risk/MaximumDrawdownPercentPortfolio.py)
and distinguishes continuous reference reporting from daily reporting as in
[Alpaca portfolio history](https://docs.alpaca.markets/us/reference/getaccountportfoliohistory-1).
The project does not adopt automatic liquidation from those references.

### External deposits, withdrawals and coin trades

Every LIVE account read is compared with the activation reference plus durable
fills, fees and acknowledged flows. An unexplained difference moves every
RUNNING LIVE session on the account, and every PAUSED one without a recovery
reason, to `NEEDS_RECONCILIATION` with recovery reason
`LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION` (admission and the loss guard report
`LIVE_ACCOUNT_FLOW_UNRECONCILED`); a session already held or paused for another
reason keeps that reason. The hard stop keeps running under this fence (see
"Hard stop while paused or fenced"). `account_risk.external_account_flow` shows
the acknowledged totals, `adjusted_reference_equity_krw`, the latest automatic
acknowledgement `last_auto_acknowledgement {amount_krw, observed_at_utc}`
(absent when there is none), and under `unexplained` the `delta_krw`,
`asset_deltas`, `differing_currencies`, `acknowledgeable` and `blocked_reasons`.
The acknowledged totals value coins at the mark, so a manual coin purchase
appears both as KRW out and as coin in.

When the account has no LIVE session that is RUNNING, PAUSED or
`NEEDS_RECONCILIATION`, there is nothing to fence: a divergent read is recorded
and the read returns OK, and the private feed stays ready. Order admission and
the send claim still compare against the ledger and refuse until the
difference is explained.

#### Automatic acknowledgement of a KRW deposit

A comparable account read that differs from the ledger only by a KRW inflow is
acknowledged by the server in the same transaction that records the read. The
acknowledgement's source is `SYSTEM_AUTO_KRW_INFLOW`, its request id carries the
server-reserved prefix `SYSTEM_AUTO_KRW_INFLOW-` (an operator or agent request id
with that prefix is refused), and it is shown as `last_auto_acknowledgement`. The
loss reference moves by the deposit and no RUNNING session is paused. Sessions
an earlier read had fenced for the account flow settle to PAUSED with no reason
and need an explicit resume, as after any reconciling read.

The server does not acknowledge automatically, and the read fences as before,
when any of these holds: a session is held or paused for another recovery
reason; own orders are open or reserved; any
balance is locked; the emergency latch is set; the activation reference is
missing or unverified; the read is not comparable (an own order in flight, or
an own effect recorded in or after the second the read was requested); or any
non-KRW currency differs. The allocations of the account's sessions do not
matter: a session without a bound allocation never buys, and an allocated
session sizes its orders and its held weight on the smaller of account equity
and its allocation, so the sizing base follows the allocation and a deposit
neither buys more nor trims a held position. A read taken for a protective stop is an ordinary account read
and follows the same rule, so a deposit seen while a paused holder's stop is
evaluated is acknowledged once and leaves RUNNING siblings running. A manual acknowledgement of a deposit the server
already took returns `NO_KRW_DIFFERENCE`.

Known limits of the hard stop and the deposit rules:

- The stop's coin check compares account totals. If the owner sells the
  session's coins by hand and then buys or deposits the same amount, the stop
  sells the recorded quantity, coins the owner thinks of as his own. To avoid
  it, stop the session and release its position record from the desktop app.
- A protective intent left pending can survive an explicit resume and is then
  admitted as a risk-reducing strategy sell. This is accepted: cancelling it
  would drop a stop that was already breached.
- There is no exchange-side stop. Upbit's order types are only limit, price,
  market and best, so no stop order rests at the venue: while the app is closed
  or host power is lost nothing judges the stop, and nothing notifies the owner
  outside the app (on macOS, active `LIVE` positions/open orders hold an
  automatic `/usr/bin/caffeinate -i -s` guard against idle/system sleep while
  the process stays running).
- The entry-only (exit-only) reading of a session is implemented in three
  places (storage, reporting and interface) plus two TypeScript ports in the
  desktop, and they can drift apart.
- A remainder below Upbit's minimum ask order (5,000 KRW) may be unsellable.
  Not verified against the venue.
- The loopback CLI lane always reports the private feed as `UNAVAILABLE`
  (`realtime_status`) and cannot call private trading reads.
- Every new build of the app needs one keychain approval click before it can
  read the Upbit credentials.
- A deposit is never acknowledged automatically when it is first seen in a
  day-rollover read, in a read judged only because it is overdue, or while any
  currency (KRW or a coin) has a locked balance, for example the owner's own
  resting manual order. Such a read fences the RUNNING sessions (they settle to
  PAUSED once the flow is explained); the hard stop keeps running, and the
  strategy waits for an explicit resume.
- An unattended app restart after a crash fails startup once when replaying a
  pending lifecycle action other than Start errors. The next launch succeeds;
  until then nothing judges the stop.
- An automatic acknowledgement advances `sequence` on every active LIVE session
  of the account, so a Pause or Stop an operator or agent prepared before the
  deposit is refused once with a sequence conflict; read the session again and
  retry.
- The held weight's numerator is the account-wide `actual_qty` of the coin, so
  coins a sibling session holds on the same market count toward this session's
  weight. The `LIVE_MARKET_HELD_BY_STOPPED_SESSION` start refusal prevents the
  case where the holder is a stopped session.

To explain a legitimate flow, call `automation_session_write`
`acknowledge_account_flow` with `expected_delta_krw` equal to the shown delta
(`"0"` when only coins differ), `expected_asset_deltas` naming every coin
difference exactly as shown, and
`confirmation: "ACKNOWLEDGE_EXTERNAL_ACCOUNT_FLOW"`. An acknowledgement in
which every part is an inflow needs `LOCAL_TRADING_READ_AND_CONTROL` (`--role control`); any outflow (a KRW
withdrawal or a coin that left the account, alone or mixed with inflows) lowers
the loss reference and is accepted only from the desktop app. The action is not
on the CLI lane. The backend re-reads the account and refuses a mismatch
(`ACCOUNT_FLOW_DELTA_MISMATCH`), a coin difference that was not named
(`NON_KRW_CURRENCY_DIFFERS`), open or reserved orders, the emergency latch, or
a missing or unverified activation reference. The acting session is a RUNNING,
PAUSED or `NEEDS_RECONCILIATION` LIVE session on the account; when the account
has none of those, a STOPPED LIVE session may act instead and stays STOPPED.

A coin difference is acknowledged only when the exchange still holds at least
what the LIVE sessions' books say they hold; the difference then becomes the
user's own holding and no session position changes. The coin is valued at the
latest finalized candle saved by a session on that account and market;
without one the acknowledgement is refused (`ASSET_MARK_UNAVAILABLE`). A
session fenced for an account flow keeps saving finalized candles (it makes no
strategy decision and sends nothing but its hard stop) so that a mark exists;
if a feed gap holds it, stop that session. Its coins then have no stop and a new
session does not take them over: sell them on Upbit or release its position
record from the desktop app before a new session on the market can start
(`LIVE_MARKET_HELD_BY_STOPPED_SESSION`).

When the exchange holds less than the sessions' books (the owner sold coins a
session holds), the acknowledgement is refused with
`NON_KRW_POSITION_SHORTFALL`, naming the sessions and the shortfall. The remedy
is three operator steps: stop that session; release its position claim from the
desktop app ("보유 기록 해제…", STOPPED LIVE sessions only); then
acknowledge the remaining difference. If no other LIVE session on the account
is RUNNING, PAUSED or `NEEDS_RECONCILIATION`, make the acknowledgement through
the stopped session itself; it stays STOPPED. Releasing a position claim and
acknowledging an outflow are desktop-only. A release sells
nothing, records no fill and no price, cannot be undone, and leaves any coins
still on the exchange as the user's own, never sold by the app; the session's
total PnL is reported as unavailable (`POSITION_RELEASED_UNPRICED`). The hand
sale's own result is the owner's flow and is not counted against the loss
limit.

The loss limit is measured on the whole account. Coins the owner holds on the
account move it with their price, and a coin that no session's market prices
blocks the loss guard, so keep no other coins on a live-trading account.

The reference is never rewritten: acknowledgements are append-only and move
`adjusted_reference_equity_krw`, which the activation loss limit uses. After an
operator acknowledgement every RUNNING LIVE session on the account and every
session fenced for the account flow is PAUSED (no recovery reason) and needs an
explicit resume; a session held for another reason keeps it. The response lists
them under `account_flow_acknowledgement.affected_sessions` with
`holds_position`. A reconciling account read settles fenced sessions the same
way, to PAUSED; nothing resumes by itself.

A PAUSED session makes no strategy decision: no entry and no strategy exit,
only the hard stop described above. A session held for any other reason
(order readback, restart, a candle gap) has no stop at all. Do not deposit, withdraw or trade by hand
while a session holds a position unless you intend to take it over, and resume
(or close the position) right after acknowledging.

### Re-entry cooldown

`reentry_cooldown_bars` (1 to 1440, requires `hard_stop_loss_bps`) holds every
decision that would increase the position for that many decision bars after a
hard-stop exit; sells and stops are never held. A held decision is recorded as
HOLD with `REENTRY_COOLDOWN`. Live sessions count from the bar after the stop
decision (one bar longer than a backtest with the same value), and bars missed
while paused or during a feed outage do not count.

## Status and portfolio reads

Two read-only private tools need `LOCAL_TRADING_READ` (`--role read`, or `--role control` / native Desktop).
They are served on loopback Trading MCP (`--trading-mcp`) and Desktop only; the CLI lane does not serve them (like every
private trading read), so `backcraft tools` does not list them.

- `live_status {session_id?}`: the server-computed state of a LIVE session
  (`state`, `headline_ko`, `cause_ko`, `alert`, `strategy_window`, the one
  `next_action` with `who` and `tool_hint`, `holdings`, `detail_codes`). The
  desktop live band renders the same projection. `amounts` (the exact numbers
  `cause_ko` names) are on the tool lane only, by design; the desktop band path
  carries none and the desktop shows its own figures.
- `portfolio_overview {}`: one overview per mode, LIVE and PAPER, never summed:
  session counts, realized/unrealized P&L and closed-trade statistics (wins,
  losses, profit factor, payoff ratio, expectancy) net of fees, folded from raw
  totals across sessions. `partial`, `roster_truncated` and `notes` state what
  the numbers cover. The result is cached for 30 seconds and concurrent callers
  share one build.

## Actual history

- `upbit_orders_closed`: provider done/cancel history with bounded intervals (at
  most seven days per provider request), limits and explicit LIVE/MOCK provenance.
- `upbit_order_get`: a specific provider order, including partial executions,
  trades and paid fees where supplied. An empty list is not a zero-position proof.
- `upbit_orders_open`: outstanding provider orders.
- `automation_session_query`: durable strategy-owned orders, fills and risk/event
  records by session; query the `ledger` action according to its current schema.

Provider history can include manual or other applications' orders. Strategy
ledger ownership is established by the recorded session/order identity. MOCK
fills and backtest/paper records must never be reported as actual executions.
Preserve unknown-versus-zero, source, mode, timestamps and exact decimal amounts.

## Stored decision review and private exports

The read-only `automation_session_query` interface also provides:

- `decisions {session_id,offset,limit}`: chronological stored BUY/SELL/HOLD decisions,
  including rejected and no-action decisions. Limits are 1–100, with an explicit next offset.
- `decision {session_id,intent_id}`: the original completed candle, exact saved
  indicator/reason/state/policy-trace JSON, frozen policy revision, linked owned
  orders/events, and up to 64 stored context candles ending at that decision.
  The evaluator is never rerun against current data to explain an old trade.
- `performance {session_id}`: exact fee-inclusive weighted-average realized
  strategy P&L, remaining cost/quantity, saved-mark valuation when supported,
  observed buy/sell funds, paid fees, net quote cashflow, and additive
  `episode_summary`. Cashflow is not profit.
- `trade_episodes {session_id}`: deterministic `0 -> >0 -> 0` strategy trade-episode
  journal (`AutomationTradeEpisodesReport`) built in persisted fill `receipt_sequence`
  order. Combines split buys and split sells into one episode, deducts fees once,
  excludes `OPEN` and `EXTERNALLY_RELEASED` episodes from closed-trade win rate,
  payoff ratio, and expectancy, computes causal holding-period MFE/MAE from stored
  candles while failing closed (`UNKNOWN_INTRABAR_RESOLUTION`,
  `INTRABAR_ORDER_AMBIGUOUS`, `MISSING_HOLDING_CANDLE_COVERAGE`) when candle
  resolution cannot determine intrabar order, and discloses the return denominator
  and capital-flow adjustment basis explicitly.
- `daily_settlement {account_identity, mode, kst_date?}`: account-level composite
  KST `[00:00, next 00:00)` daily settlement (`AutomationAccountDailySettlement`)
  that decomposes `account_equity_change_krw` into four independently computed
  components (`strategy_net_pnl_total_krw`, `net_external_flows_krw`,
  `non_strategy_valuation_delta_krw`, `reconciliation_residual_krw`) and preserves
  each session's own attributed P&L, fees, and `source_digest` without copying
  whole-account equity changes onto individual sessions. Multi-session Alexandria
  receipts bind canonical ascending `session_digests` covering every session for
  `(mode, account_identity, kst_date)` (`ALEXANDRIA_RECEIPT_PARTIAL_SESSION_COVERAGE`
  rejects partial coverage), flag late-fill updates with `amendment_required` /
  `supersedes_source_digest`, and preserve legacy pre-migration-0031 receipts
  untouched (`ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY` when a saved receipt
  matches only `PRE_V31_FILL_ORDER`). Import verified Alexandria receipts through
  the sole database owner via CLI/Desktop `daily_debrief_receipt`
  (`backcraft call daily_debrief_receipt` or `backcraft daily-debrief-receipt`,
  which routes via `.cli-endpoint.json` when a server owns the root).
- `period_review`: bounded period-scoped ledger and debrief query for
  long-running sessions that exceed the whole-session 50,000-fact / 32 MiB cap.
  Accepts either a canonical `kst_date` (`YYYY-MM-DD`) or an explicit UTC
  half-open range, carries forward verified opening inventory/cost/fees from
  prior history, supports pinned `ledger_version` pagination (surfacing a new
  correction version when late fills arrive without mutating the pinned view),
  and distinguishes actual zero-trade periods from insufficient evidence or
  query errors.
- `export_manifest {session_id}` and `export_read`: complete bounded CSV,
  performance and original-snapshot files over the same private read capability.
- `approval_check`, `approval_get`, `approvals`, `adoption_policy`, and
  `adoption_audit`: read-only inspection of registered strategy adoption
  approvals (pre-result criteria causality `criteria_frozen_at_utc <= evaluation_completed_at_utc`,
  frozen policy/dataset/cost/window/risk ceilings), per-account enforcement policy
  (`OBSERVE_LEGACY` vs `ENFORCE_LIVE_APPROVAL`), observe-first field-by-field
  session comparison, and append-only refusal/binding/expiry audits.
- `account_capital_cap`, `session_capital`, `capital_allocations`, and
  `capital_events`: read-only reconciliation of the account-wide shared capital
  cap, approval-bound per-strategy capital allocations/recalls, append-only
  allocation events, and 5-way segregation (`UserHeld` manual holdings, external
  flows, unresolved orders, held funds, and strategy unreserved cash). Legacy
  sessions without an allocation record report `capital_allocation: null`
  (`unattributed_legacy_session: true`) without guessing or backfilling history.

### Strategy adoption gate and capital allocation writes (`--role control` / Desktop)

- `automation_adoption_write` (`register_approval`, `set_adoption_policy`,
  `bind_approval`): registers immutable approvals, switches enforcement mode
  (relaxing `ENFORCE_LIVE_APPROVAL` to `OBSERVE_LEGACY` is Desktop-only), and
  binds legacy sessions after observe-first verification. Non-Desktop `LIVE`
  `register_approval` requests are bounded to `approved_capital_krw <= 100,000`
  KRW, required `approved_risk.hard_stop_loss_bps`, and
  `approved_capital_krw * hard_stop_loss_bps / 10_000 <= 20,000` KRW; requests
  exceeding these trial boundaries are refused with `DESKTOP_APPROVAL_REQUIRED`
  and persisted for owner review via
  `automation_session_query(action="rejected_adoption_requests")` and native
  Desktop confirmation. Under `ENFORCE_LIVE_APPROVAL`, `LIVE`
  `automation_session_write(start)` requires a
  matching `approval_id` (`APPROVAL_REQUIRED_BY_POLICY`); single-field tampering
  is refused before session creation and recorded in `adoption_audit`. Mid-run
  approval expiry blocks new `Bid` entries (`APPROVAL_EXPIRED_NEW_ENTRY_BLOCKED`)
  and releases expired reserved buys before send while permitting healthy
  risk-reducing `Ask` exits — without automatic immediate liquidation/pause and
  without bypassing `LiveOrderControl` send OFF, `TradingControl` emergency stop,
  or reconciliation fences (the one order admitted under a fence is the hard
  stop under `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION` or a plain pause, which
  sells the session's own coins only).
- `automation_capital_write` (`set_account_cap`, `allocate_capital`,
  `update_allocation`, `recall_capital`, `bind_allocation_session`): idempotent
  (`request_id`) and version-CAS (`expected_version`) capital governance ledger.
  Non-Desktop callers may only tighten an existing account cap (`set_account_cap`
  creating an initial cap, raising any `max_*` limit, or lowering
  `account_held_funds_krw` returns `DESKTOP_APPROVAL_REQUIRED`), and non-Desktop
  `LIVE` `allocate_capital` / `update_allocation` requests are bounded to
  `allocated_amount_krw <= 100,000` KRW and `risk_limits.max_loss_krw <= 20,000`
  KRW (`DESKTOP_APPROVAL_REQUIRED`). Binding any allocation to a session
  verifies the session's `market`, `decision_interval`, and `hard_stop_loss_bps`
  (`<= approval.hard_stop_loss_bps`, required on `LIVE`) across all exposures.
  Account caps form a hard upper bound (`sum(active allocated_amount_krw) +
  account_held_funds_krw <= max_account_capital_krw` and `effective_limit =
  min(strategy_limit, account_cap, session_risk)`). Order admission verifies
  available cash + upfront fees in one atomic `Immediate` SQLite transaction to
  prevent concurrent double-reservation across strategies; reaching a strategy
  or account loss limit blocks new `Bid` risk while risk-reducing `Ask` orders
  follow existing `exit_risk` safety gates.

Review/export is still available with actual order sending OFF. It does not start,
resume, cancel or submit anything. A local Trading MCP role (`read` or `control`)
is required even for export chunks; private files are not registered in the research
`artifact_query` catalog.

Saved restart-replay `POLICY_WARMUP` HOLD records remain available in the review
timeline. Reports count these separately as `warmup_record_count`; they do not
inflate policy decision or HOLD signal counts.

The GUI's session review control shows the candle context, indicators, original
reason codes and matched-rule/state trace alongside performance and coverage.
Its privacy mask hides amounts and indicator values. Explicit export writes files
to a chosen local directory; exported files include private monetary records.

The export manifest lists `decisions.csv`, `orders.csv`, `fills.csv`, `report.json`,
`report.md` and `snapshot.json`. For each `export_read`, supply its `file` enum
(`decisions_csv`, `orders_csv`, `fills_csv`, `report_json`, `report_markdown`, or
`snapshot_json`), byte `offset`, `expected_sha256` and `expected_snapshot_digest`
from that manifest. The response contains at most 65,536 source bytes encoded
as HEX, chunk/whole hashes, lengths and next offset. Verify every chunk and the
final length/hash. If any saved fact changes, a digest mismatch rejects the read;
obtain a new manifest instead of mixing snapshots. Current whole-session bounds
are 50,000 total facts and 32 MiB per snapshot/file; exceeding them is an explicit
RESOURCE_LIMIT, never a truncated complete report.

CSV is UTF-8/RFC4180-compatible, preserves exact decimal strings and UTC clocks,
and neutralizes spreadsheet formulas in untrusted text. Fees are recorded once
per order in `orders.csv`, not repeated as a debit for each partial fill. The
original snapshot preserves fee accruals and fill provenance for audit.

P&L requires an attributable opening inventory reference: a matching account
snapshot after session creation, observed and received strictly before the first owned
order within its frozen freshness limit. Missing evidence or nonzero inherited
inventory leaves affected P&L unavailable. Open/uncertain orders or incomplete
fill coverage also remain explicit. Mark valuation uses a saved completed candle
strictly after the last fill; an equal timestamp cannot prove post-fill ordering.
An opening balance stamped in the same second as the first order cannot prove
pre-order ordering and is excluded, even if its quantity is zero.
Reports include the exact mark observation ID/content digest and opening reference.
Current balances/prices are never substituted for missing historical evidence.
Session return/drawdown ratios are unavailable without attributable capital and
an equity series; account-wide balances are not silently treated as session capital.
These limitations and methodology are included in both GUI and exported reports.
