# paper_session_write

Create and start, pause, resume or stop a persistent paper-trading session. A session receives completed
bars over the Upbit public WebSocket; after a disconnect or restart it backfills the missing span over
REST, then returns to the WebSocket. Fills are simulated on a virtual account (`"mode":"SIMULATED"`).

Side effect: write. Creates no orders and touches no account.

## Actions

| action | Required | Purpose |
|---|---|---|
| `start` | `request_id`, `policy_ref`, `decision_interval`, `execution_resolution`, `latency_ms`, `execution`, `markets` (+ optional `orderbook_execution`, `protection`) | create and start a session |
| `pause`, `resume`, `stop` | `request_id`, `session_id`, `expected_sequence` | change state; `stop` is irreversible |

- `policy_ref` is an exact `{policy_id, revision_id, definition_digest}` from `policy_write` or
  `policy_query`.
- `markets[]`: 1..20 entries `{market, initial_cash, costs, market_rules}`; `market_rules` accepts only
  `{"kind":"SIMULATED_SCENARIO", assumption_label, min_notional, quantity_step, ticks}`.
- `execution`: `NEXT_BAR_OPEN` (`participation_cap`), `PASSIVE_BUY`, `PASSIVE_LIMIT`.
- `orderbook_execution` (optional): `{"max_orderbook_age_seconds": 1..=120 (default 15), "max_spread_bps"?: "<decimal>", "max_estimated_slippage_bps"?: "<decimal>"}`.
  When set, genuinely live finalized candles execute immediately at `candle.close_time_utc` against a fresh
  Upbit `OrderbookSnapshot` VWAP (no synthetic slippage double-counting), while historical catch-up candles
  automatically fall back to causal `NEXT_BAR_OPEN` so live books never leak into past bars. `paper_session_query`
  `start_options` also exposes the `"upbit-krw-spot-realistic"` preset (`1,000,000 KRW`, `5 bps` fees,
  `5,000 KRW` minimum order, 11 Upbit KRW tick bands, and live orderbook VWAP defaults). Note: the realistic
  preset defaults synthetic spread/slippage/impact to `0`, so bar-based protection stops fill at the exact
  trigger unless non-zero `slippage_bps` is configured.
- `protection` (optional): `PositionProtectionPolicy` (`hard_stop_loss_bps`, `take_profit_bps`,
  `trailing_stop_bps`, `reentry_cooldown_bars`, `intrabar_path`). Evaluates intrabar OCO protection on each
  completed live bar with full engine parity (even on `orderbook_execution` sessions, protection exits settle
  on the bar so the independent verifier can prove the fill price). While paused or in `PROVIDER_RECOVERY`,
  no trades fire (trailing peak still advances across catch-up bars), so stops resume on the next live bar.
  Because one `CANDLE_PROCESSED` event can hold both a protection exit signal and a same-close strategy
  signal, pass `signal_id` when reviewing a multi-signal event via `paper_review_query`.
- `expected_sequence` must equal the session's current `sequence` (from the last `get` or receipt).
- There is no `mode` field: this tool cannot start real trading. Do not use it in place of the LIVE
  strategy tools.

## Example

```json
{
  "action": "start",
  "request_id": "paper-start-001",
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
        "assumption_label": "Example scenario: 5bp fees, 2bp slippage"
      },
      "market_rules": {
        "kind": "SIMULATED_SCENARIO",
        "assumption_label": "Example scenario: 5000 KRW minimum order, 1000 KRW tick",
        "min_notional": "5000",
        "quantity_step": "0.00000001",
        "ticks": [{"lower_bound": "0", "tick": "1000"}]
      }
    }
  ]
}
```

```text
{"receipt":{"action":"start","outcome":"APPLIED","request_id":"paper-start-001","sequence":0,"session_id":"paper-session-514d…"},
 "session":{"state":"RUNNING","mode":"SIMULATED","sequence":0,"event_count":0,
            "markets":[{"market":"KRW-BTC","cash_total":"1000000","quantity":"0","freshness":"OFFLINE",
                        "verification":{"status":"PASS","reason":"PAPER_INDEPENDENT_VERIFICATION_PASS; ..."},...}]}}
```

Then `{"action":"pause","request_id":"paper-pause-001","session_id":"paper-session-514d…","expected_sequence":0}`
gives `sequence` 1 and `PAUSED`; `resume` with `expected_sequence:1` gives 2 and `RUNNING`; `stop` with 2
gives 3 and `STOPPED`.

Real-time orderbook VWAP execution example:

```json
{
  "action": "start",
  "request_id": "paper-start-vwap-001",
  "policy_ref": {
    "policy_id": "policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9",
    "revision_id": "policy-revision-ea55192a516662ef2aecf34ceb14ee0d4f395d1f9666f69ec14d6394264fcc17",
    "definition_digest": "ab88deaf26baf2916d18aadaa2ab4e513faa2f54f1fe8c13aabf6a22a6aeee59"
  },
  "decision_interval": "m5",
  "execution_resolution": "m5",
  "latency_ms": 0,
  "execution": {"kind": "NEXT_BAR_OPEN", "participation_cap": "0.01"},
  "orderbook_execution": {
    "max_orderbook_age_seconds": 15,
    "max_spread_bps": "30",
    "max_estimated_slippage_bps": "30"
  },
  "markets": [
    {
      "market": "KRW-BTC",
      "initial_cash": "1000000",
      "costs": {
        "buy_fee_bps": "5", "sell_fee_bps": "5", "maker_fee_bps": "5",
        "half_spread_bps": "0", "slippage_bps": "0", "impact_bps": "0",
        "assumption_label": "Upbit KRW spot 5bp fee with live orderbook VWAP"
      },
      "market_rules": {
        "kind": "SIMULATED_SCENARIO",
        "assumption_label": "Upbit KRW spot realistic 5000 KRW min order, 1000 KRW tick",
        "min_notional": "5000",
        "quantity_step": "0.00000001",
        "ticks": [{"lower_bound": "0", "tick": "1000"}]
      }
    }
  ]
}
```

## Notes

- Keep `receipt.session_id` and `receipt.sequence`. `freshness` is `OFFLINE` until the first completed
  bar, then `LIVE`.
- Each market carries `verification`, e.g. `{"status":"PASS","reason":"PAPER_INDEPENDENT_VERIFICATION_PASS; …"}`.
  PASS covers accounting, events, references and fact idempotence only; the reason lists what is
  `NOT_VERIFIED`, strategy logic included, so a PASS is not a strategy check.
- The same `request_id` with the same content returns the first receipt with `"outcome":"REPLAYED"` and
  changes nothing. After a lost reply, resend it or read it with `paper_session_query` `request`; do
  not resubmit under a new id.
- A decision bar is evaluated when the next bar completes, so a signal appears one bar late and fills
  at that next bar's open. An `h4` session records nothing for up to four hours.
- `drawdown_amount`/`drawdown_fraction` are the drawdown at the latest mark, not the session maximum.
- `d1` has no WebSocket candle on Upbit and is read over REST only. Check `event_count` after the first
  daily close before relying on a `d1` session.
- A policy that reads another market subscribes to that market's feed too and holds a decision until
  its bar arrives. Upbit makes no candle for a span without trades, so a thin reference market makes the
  session wait for absence proof (`PROVIDER_RECOVERY`) or stop often. In `RECOVERY_REQUIRED`,
  `FEED_GAP` is an unconfirmed feed-continuity gap; `PROVIDER_GAP` means exchange absence evidence is
  missing, inconsistent or contradicted.
- A paper session steps across a minute the provider confirms had no trades. A LIVE or mock automation
  session does not; it goes into recovery (`MISSING_FINALIZED_CANDLE_GAP`).

## Errors

- `CONFLICT: paper session sequence conflict …: expected 999, current 0`: read `get`, resend with a new
  `request_id`.
- `CONFLICT: request_id … was already used for a different paper_session_write payload`
- `CONFLICT: cannot apply Resume to paper session … in state Stopped`
- `INPUT_HASH_MISMATCH: policy reference definition digest mismatch`: copy the digest from `policy_query`.
- `INVALID_CONFIG: paper session requires 1..=20 markets`
- `unknown field mode` (`-32602`)

Paper results are not live-account performance. Start and stop sessions only within the user's scope.

Schema: [`schema/tools/paper_session_write.json`](schema/tools/paper_session_write.json),
or `backcraft tool-schema paper_session_write --action start`.
