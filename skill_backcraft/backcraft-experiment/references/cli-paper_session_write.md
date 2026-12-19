# `paper_session_write` — CLI usage

`paper_session_write` creates and starts (`start`), pauses, resumes and stops real-time paper-trading (paper)
sessions (writes). A session receives completed bars over the Upbit public WebSocket; when disconnected or restarted it
causally backfills the missing span via REST, then returns to WebSocket. Fills are simulations on a virtual account,
unrelated to real orders or accounts (`"mode":"SIMULATED"`). Real-account automated trading is MCP `automation_session_write`
(`LIVE` only); do not mix it with this tool. Do not start `MOCK` mode with `automation_session_write`.

Prerequisite: a policy reference `{policy_id, revision_id, definition_digest}` (`policy_write`/`policy_query`).
Read startable intervals, limits and the built-in policy list with MCP `paper_session_query` (`start_options`).
After start, view state and events with MCP `paper_session_query` (`get`/`events`/`review_events`/`request`), and
stored decision reviews with `paper_review_query` (backcraft-results `references/cli-paper_review_query.md`).

Not in the public MCP list. Run with `backcraft call paper_session_write --request <file | -> [--pretty]`.

## Action summary

| action | Required fields | Content |
|---|---|---|
| `start` | `request_id`, `policy_ref`, `decision_interval`, `execution_resolution`, `latency_ms`, `execution`, `markets` | create and start a new session |
| `pause` / `resume` / `stop` | `request_id`, `session_id`, `expected_sequence` | state change. `stop` is irreversible |

- `markets[]`: 1~20 entries. Each entry `{market, initial_cash, costs, market_rules}`. `market_rules`
  accepts only `{"kind":"SIMULATED_SCENARIO", assumption_label, min_notional, quantity_step, ticks}`.
- `execution`: `NEXT_BAR_OPEN`(`participation_cap`), `PASSIVE_BUY`, `PASSIVE_LIMIT`.
- `start_options` limits (measured): `active_sessions` 8, `markets_per_session` 20,
  `recovery_bars_per_market_interval` 199. Check per-policy startability with `policy_options[].supported` and
  `unavailable_reason`.
- `request_id`: same ID with same content returns the first receipt with `"outcome":"REPLAYED"`. Same ID with different
  content is `CONFLICT`.
- `expected_sequence`: must equal the session's current `sequence` (CAS). Use the `sequence` from the latest `get` or the
  last receipt.
- The request has no `mode` field. This tool cannot start real trading (adding `mode` gives `unknown field`).

## Example 1. `start`

```json
{
  "action": "start",
  "request_id": "skill-paper-start-001",
  "policy_ref": {
    "policy_id": "policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9",
    "revision_id": "policy-revision-ea55192a516662ef2aecf34ceb14ee0d4f395d1f9666f69ec14d6394264fcc17",
    "definition_digest": "ab88deaf26baf2916d18aadaa2ab4e513faa2f54f1fe8c13aabf6a22a6aeee59"
  },
  "decision_interval": "h1",
  "execution_resolution": "h1",
  "latency_ms": 0,
  "execution": {"kind": "NEXT_BAR_OPEN", "participation_cap": "0.01"},
  "markets": [
    {
      "market": "KRW-BTC",
      "initial_cash": "1000000",
      "costs": {
        "buy_fee_bps": "5", "sell_fee_bps": "5", "maker_fee_bps": "5",
        "half_spread_bps": "0", "slippage_bps": "2", "impact_bps": "0",
        "assumption_label": "Example scenario: assumes 5bp fees, 2bp slippage"
      },
      "market_rules": {
        "kind": "SIMULATED_SCENARIO",
        "assumption_label": "Example scenario: 5000 KRW minimum order, 1000 KRW tick size",
        "min_notional": "5000",
        "quantity_step": "0.00000001",
        "ticks": [{"lower_bound": "0", "tick": "1000"}]
      }
    }
  ]
}
```

```sh
backcraft call paper_session_write --request paper-start.json
```

Actual response (summary):

```json
{"receipt":{"action":"start","outcome":"APPLIED","request_id":"skill-paper-start-001","sequence":0,
            "session_id":"paper-session-514db8700c66d0d480642b2aa9ac4878204b9d3ad9cf7f7a02aaecd759f4ff6e"},
 "session":{"state":"RUNNING","mode":"SIMULATED","sequence":0,"event_count":0,
            "markets":[{"market":"KRW-BTC","cash_total":"1000000","quantity":"0","freshness":"OFFLINE",
                        "last_finalized_candle_at":null,"benchmark_null_reason":"INSUFFICIENT_HISTORY",
                        "verification":{"status":"PASS","reason":"PAPER_INDEPENDENT_VERIFICATION_PASS; ..."}}]}}
```

Next step: keep `receipt.session_id` and `receipt.sequence`. Right after start `freshness` is
`OFFLINE`; it becomes `LIVE` after the first completed bar. Measured: an `m1` session showed, about 1 minute later in `get`,
`"freshness":"LIVE"` and `sequence` 1. Later fills and P&L depend on real prices, so this
document carries no results (request accepted by the server; actual fill results are not evidence for this document).

Reading a running session:

- A decision bar is evaluated when the following bar completes, so a signal appears one bar after the bar it
  belongs to, and its fill is at that following bar's open. An `h4` session records nothing for up to four hours.
- `drawdown_amount` and `drawdown_fraction` are the drawdown from the peak at the latest mark, not the session's
  maximum drawdown. Compute a maximum from the mark history.
- `d1` has no WebSocket candle on Upbit and is read over REST only. A `d1` session started on 2026-12-19 had no
  heartbeat and no event during its first day; whether it evaluates at the next 00:00 UTC bar was not observed.
  Check `event_count` after the first daily close before relying on a `d1` session.

## Example 2. `pause` → `resume` → `stop`

```json
{"action":"pause","request_id":"skill-paper-pause-001","session_id":"paper-session-514db8700c66d0d480642b2aa9ac4878204b9d3ad9cf7f7a02aaecd759f4ff6e","expected_sequence":0}
```

Actual receipt: `{"action":"pause","outcome":"APPLIED","expected_sequence":0,"sequence":1,...}`, session `state` `PAUSED`.
`resume` (`expected_sequence:1`) → `sequence` 2, `RUNNING`. `stop` (`expected_sequence:2`) → `sequence` 3,
`STOPPED`, `stopped_at` recorded. Resending the same `pause` request returns `"outcome":"REPLAYED"` and the original
`sequence` 1, and the session state does not change.

Next step: if the response was lost, resend with the same `request_id` or read the receipt with MCP `paper_session_query`
(`request`, `request_id`). Do not resubmit the same change under a new `request_id`.

## External `source_market` policies

A `start` with a KRW-ETH policy referencing KRW-BTC h4 indicators (`decision_interval:"m15"`) is accepted by the
server (`"outcome":"APPLIED"`, `RUNNING`). The session also subscribes to the reference market's `(source_market, source_interval)`
completed-bar feed and holds that decision if the reference bar has not arrived yet. Upbit creates no candles for spans
without trades, so when the reference market has an empty span the session waits for absence proof (`ProviderAbsenceSpan` /
`PROVIDER_RECOVERY`). Distinguish `RECOVERY_REQUIRED` recovery causes clearly: `FEED_GAP` indicates an unconfirmed or broken
feed-continuity gap requiring investigation, whereas `PROVIDER_GAP` blocks when exchange absence evidence is missing,
inconsistent, or contradicted. Using a thinly traded market as the reference can make the session stop often. Paper shadow
replay rejects such policies, and review audit source-indicator reconciliation reports `Unsupported`.

## Common errors

- `CONFLICT: paper session sequence conflict for paper-session-…: expected 999, current 0`:
  read the current `sequence` with `get` and resend with a new `request_id`.
- `CONFLICT: request_id skill-paper-start-m1-001 was already used for a different paper_session_write payload`
  (`offending_field: request_id`): use a new `request_id`.
- `CONFLICT: cannot apply Resume to paper session … in state Stopped`: a stopped session cannot be resumed.
- `INPUT_HASH_MISMATCH: policy reference definition digest mismatch`: `definition_digest` differs from the
  revision. Use the value from `policy_query` (`get`) verbatim.
- `INVALID_CONFIG: paper session requires 1..=20 markets`.
- `unknown field \`mode\`, expected one of \`request_id\`, \`policy_ref\`, ...` (`code -32602`).

## When you need more schema

`backcraft tool-schema paper_session_write --action start` (6,709 bytes). `pause`/`resume`/`stop` are
about 0.8 KB each; full 8,131 bytes.

## Safety rules

- A simulated session; it creates no real orders. Do not report results as real-account performance (word the report in the user's language).
- Start and stop sessions only within the user's requested scope. `stop` is irreversible.
- Do not use this tool as a substitute for starting real trading or changing `live_order_control`.
