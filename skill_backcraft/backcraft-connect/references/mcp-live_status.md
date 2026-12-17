# `live_status` — MCP usage

`live_status` is the one server-computed answer to "what state is this LIVE session in and what is the next
step". The desktop live band renders the same projection; the desktop no longer derives status itself, so
an AI and the owner always see the same state. Read-only: it changes no session, order or control.

## Access

- Route: MCP with an OAuth grant that includes `trading:read` (`lab_status.scope.private_api` is
  `SCOPED_OAUTH_TRADING_READ` or `SCOPED_OAUTH_TRADING_READ_AND_CONTROL`), or the native desktop.
- CLI: `backcraft tools` and `backcraft tool-schema live_status` list it, but `backcraft call live_status`
  is refused by design (private trading reads are not served on the loopback CLI lane). The error is
  `CONFLICT` with `private Upbit account, order and control tools require the native desktop capability or an
  explicitly scoped OAuth trading grant`. Use the MCP route; do not retry through the CLI.
- An OAuth connection without `trading:read` is refused too (an insufficient-scope error). Any owner-approved
  OAuth connection on the production trading server includes `trading:read`; re-authorize it.

## Request

`{}` projects the account's LIVE view (the session the desktop would show first).
`{"session_id":"<automation session id>"}` projects that session. No other field is accepted.

## Response (`LiveStatusProjection`)

| Field | Meaning |
|---|---|
| `as_of_utc` | When the projection was built |
| `session_id`, `market` | Projected session and market; `null` when there is no LIVE session |
| `state` | One of `RUNNING`, `PAUSED`, `NEEDS_RECONCILIATION`, `ACCOUNT_FEED_DOWN`, `NO_SESSION`, `WINDOW_ENDED_GUARDING_STOP`, `OUTSIDE_WINDOW`, `STOPPED_HOLDING_RECORD`, `STOPPED`, `FAULTED`, `NEEDS_ATTENTION`, `ENTRY_BLOCKED`, `EMERGENCY_STOPPED`, `UNKNOWN` |
| `headline_ko`, `cause_ko` | Plain-language headline and cause for the owner (Korean) |
| `alert` | `true` when the account holds, or may hold, a position in a state that needs the owner (emergency stop, account feed down, reconciliation, pause, fault, or an unmanaged position while running); not by itself proof that no stop runs |
| `strategy_window` | `{active_from, active_until, ended}`, or `null` |
| `next_action` | `{id, label_ko, enabled, disabled_reason_ko, who, tool_hint, target_session_id}` |
| `holdings` | `{symbol, account_total_quantity, strategy_bought_quantity, unavailable_reason}`, or `null` |
| `detail_codes` | Raw reason codes and ids behind the state |
| `amounts` | The amounts `cause_ko` names: `[{kind, label_ko, value, unit}]`; omitted when there are none |

States are evaluated highest priority first: `EMERGENCY_STOPPED`; `NO_SESSION` (or `STOPPED_HOLDING_RECORD`
when another session still holds a record); `ACCOUNT_FEED_DOWN` for a running, paused or reconciling session;
`NEEDS_RECONCILIATION`; `PAUSED`; `FAULTED` or `NEEDS_ATTENTION` (approval wait); `STOPPED_HOLDING_RECORD` or
`STOPPED` for a stopped session; then, for a running session, `NEEDS_ATTENTION` (unmanaged position),
`UNKNOWN` (send switch or entry readiness not read), `OUTSIDE_WINDOW` (held outside the window with no stop), `STOPPED_HOLDING_RECORD`, `ENTRY_BLOCKED`,
`WINDOW_ENDED_GUARDING_STOP` or `OUTSIDE_WINDOW`, and last `RUNNING`. `UNKNOWN` means the server could not
establish the state; it is never "fine".

`PAUSED` and `NEEDS_RECONCILIATION` do not by themselves mean the position is unprotected: a `LIVE` session
keeps its hard stop while `PAUSED` with no recovery reason and under `LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION`
(paused or not). Any other recovery reason (order readback, restart, a candle gap) leaves a held position with no
stop. Read the reason from `detail_codes`.

`next_action.id` is `NONE`, `REFRESH`, `RESUME`, `ACK`, `RELEASE` or `RESTART_ACCOUNT_FEED` (restart the private
account connection; desktop only, `who: OWNER_DESKTOP`, no `tool_hint`). `who` says who may take it:

| `who` | Meaning for an AI |
|---|---|
| `NONE` | Nothing to do; the condition clears by itself or there is no step |
| `AI` | An AI step, for example starting a new session |
| `AI_OR_OWNER` | An AI may take it through `tool_hint` (for example `live_status`, `automation_session_write resume`, `automation_session_write acknowledge_account_flow`); a write needs `trading:control` and the owner's explicit go for that single action |
| `OWNER_DESKTOP` | Owner only, in the desktop app (an outflow acknowledgement, releasing a position claim, restarting the account connection, a server setting, an exchange-side fix). Tell the owner; there is no MCP route |

`id: NONE` means there is no button step; `who` still says whose move it is (for example `NO_SESSION` gives
`who: AI`, meaning the AI starts a new session when asked, which never takes over a stopped session's
coins: while one still holds coins on that market the start is refused with
`LIVE_MARKET_HELD_BY_STOPPED_SESSION`; `OWNER_DESKTOP` means tell the owner). For any other
`id`, `enabled: false` comes with `disabled_reason_ko`; do not attempt that step until a later read enables it.
`holdings` gives exactly two numbers: what the account really holds of `symbol` (including locked) and what
the account's LIVE strategies bought on that market. `null` means not freshly read, never zero.

`amounts` lists the numbers the cause sentence names, and `cause_ko` ends with the same numbers in plain
Korean (for example `장부와의 차이는 입금 +50,000원입니다`). `value` is an exact decimal string, signed for an
account-flow difference; `unit` is `KRW` or the coin code. Each amount is chosen from the session's own
fields, whatever `state` the ladder picked. An amount appears only when its field was read: a missing one is
left out, never sent as zero. `kind` is one of:

| `kind` | When it appears |
|---|---|
| `ACCOUNT_FLOW_DIFFERENCE_KRW`, `ACCOUNT_FLOW_DIFFERENCE_ASSET` | The account does not reconcile: observed minus expected, in KRW (omitted when 0) and per coin |
| `LAST_AUTO_ACKNOWLEDGED_DEPOSIT_KRW` | The server has auto-acknowledged a KRW deposit; the latest one |
| `LOSS_USED_KRW`, `LOSS_LIMIT_KRW`, `LOSS_REMAINING_KRW` | The daily or since-activation loss guard blocks new risk; remaining is limit minus used, not below zero |
| `OPEN_ORDER_LOCKED_KRW` | Open orders hold KRW on the exchange (a sell order locks coin, not KRW) |
| `CAPITAL_ALLOCATED_KRW`, `CAPITAL_AVAILABLE_FOR_BUY_KRW` | The strategy's capital allocation is not valid for new risk or its strategy loss limit is reached |
| `ACCOUNT_HOLDING_QUANTITY`, `STRATEGY_BOUGHT_QUANTITY` | Either holding number is above zero; the two are never subtracted |

Amounts are on the `live_status` tool lane only, by design. The desktop band reads the same projection
without them and shows its own figures (which follow the balance privacy mask). The KRW value of the
holdings is not available here.

## How to use it

- Branch on `state`, `next_action.id`, `next_action.who`, `next_action.enabled` and `detail_codes`. Relay
  `headline_ko`, `cause_ko`, `label_ko` and `disabled_reason_ko` to the owner verbatim (translate only on
  request); do not parse them.
- `alert: true` is the first thing to tell the owner.
- After any write, call `live_status` again instead of assuming the new state.
- For per-session detail (ledger, protection, account flows) continue with
  `automation_session_query(action="dashboard")`; for feed health, `realtime_status`.

## Example

Shape derived from the contract; not executed while writing this page.

```json
{"as_of_utc":"2026-12-16T03:00:00Z","session_id":"automation-session-…","market":"KRW-BTC",
 "state":"NEEDS_RECONCILIATION","headline_ko":"…","cause_ko":"…","alert":false,
 "strategy_window":{"active_from":null,"active_until":null,"ended":false},
 "next_action":{"id":"ACK","label_ko":"…","enabled":true,"disabled_reason_ko":null,"who":"AI_OR_OWNER",
   "tool_hint":"automation_session_write acknowledge_account_flow","target_session_id":"automation-session-…"},
 "holdings":{"symbol":"BTC","account_total_quantity":"0.01","strategy_bought_quantity":"0.01","unavailable_reason":null},
 "detail_codes":["LIVE_ACCOUNT_FLOW_REQUIRES_RECONCILIATION"],
 "amounts":[{"kind":"ACCOUNT_FLOW_DIFFERENCE_KRW","label_ko":"장부와 다른 원화","value":"50000","unit":"KRW"}]}
```

## Safety rules

- Read-only. A status read is never approval to resume, acknowledge or turn sending ON.
- Never acknowledge an account flow on the owner's behalf; never include trading tokens, Upbit API keys or
  owner approval codes in any handoff.
