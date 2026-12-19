# `policy_write` — CLI usage

`policy_write` creates immutable revisions of a policy (quant policy). `create` makes a new policy and its first revision,
`revise` a new revision of an existing policy, `sweep` one policy per parameter candidate (writes).
`preflight` and `compile_preview` store nothing. Existing revisions are never deleted or
changed. The response's `reference` (`{policy_id, revision_id, definition_digest}`) goes verbatim into later `plan_backtest`
`policy_selections`, `paper_session_write` `policy_ref`, and `research_suite` templates.
Query the current head with `policy_query` (`list`/`get`), which is also on MCP.

Not in the public MCP list. Run with `backcraft call policy_write --request <file | ->`
(see "Tools run through the CLI" in SKILL.md). The IDs and digests below are values actually received from a throwaway server;
in your own environment use the values in your responses.

## Action summary

| action | Purpose | Required fields | Notes |
|---|---|---|---|
| `compile_preview` | compile compact DSL → canonical `PolicyDefinition`, compute warmup and warnings | `spec` | optional `decision_interval`. Stores nothing |
| `create` | new policy + revision 1 | `request_id`, `definition` | other fields give `unknown field` |
| `revise` | add a new revision | `request_id`, `policy_id`, `expected_parent_revision_id`, `definition` | `CONFLICT` if the parent is not the current head |
| `preflight` | estimate sweep candidate count and size | `request_id`, `family`, `template`, `mode` | optional `research`. Stores nothing |
| `sweep` | create a policy per candidate | same as `preflight` | distinct-candidate cap 32 |

- `request_id` is the idempotency key. Same `request_id` with same content returns the same response again.
  If the content changes, use a new `request_id` (different content under the same ID is `CONFLICT`).
- `definition.schema_version` is `"1.0"`. `program.kind` is `BUILTIN` or `RULES`.
- `BUILTIN` strategies: `S1`·`S5`·`S1_COVERAGE_CONTROL` (`state:{ema_length, vol_length, k}`),
  `S2` (`entry_length`, `exit_length`), `S3` (`rsi_length`, `trend_length`, `entry_threshold`,
  `exit_threshold`, `max_holding_bars`, `signal_expiry_bars`), `S4` (`state`, `target_annual_vol`,
  `vol_floor`, `rebalance_band` (decimal string)), `BUY_AND_HOLD` (no fields).
- Do not hand-write the AST for `RULES` definitions; use the `definition` from the `compile_preview` result as is.
  The `definition_digest` from `create` equals the `definition_digest` returned by `compile_preview`.
- The `family` of a user-made policy comes back as `OTHER` in responses. family is for classification.

## Compact DSL (`spec` of `compile_preview`)

- `spec`: `name` (required), `description`, `indicators:[{id, expr}]`, `states:[{id, initial, scope, next}]`,
  `rules:[{id, role?, when, target}]` (required), `fallback` (required), `signal_expiry`.
- Indicator `expr`: `close`, `open`, `high`, `low`, `volume`, `quote_turnover` (no arguments),
  `sma|ema|rsi|sample_vol|annual_vol|z_score|roc|drawdown_from_high(close, N)`,
  `prior_high(N)`, `prior_low(N)`, `atr(N)`, `bollinger_upper|lower|bandwidth|percent_b(close, N, k)`,
  `macd_line(close, fast, slow)`, `macd_signal|macd_histogram(close, fast, slow, signal)`.
  The series argument (`close` etc.) can be omitted. Put keyword arguments `interval=h4` (`m1/m5/m15/h1/h4/d1`) and
  `market=KRW-BTC` after positional arguments. Any other function (e.g. `vwap`) is rejected.
- Rule expressions: comparison `> >= < <= ==`, logic `and/or/not` (or `&& || !`), arithmetic `+ - * /`,
  `min(a,b)`, `max(a,b)`, `abs(x)`, `clamp(x,lo,hi)`, `if(condition, a, b)`, `crosses_above(a,b)`,
  `crosses_below(a,b)`, position `position == LONG|CASH`, `in_position`, `is_long`, `is_cash`.
- Basic operands (usable without declaration): `held_bars`, `held_seconds`, `actual_weight`, `actual_qty`,
  `entry_price`, `unrealized_return_bps`, `trailing_drawdown_bps`, `liquidation_net_return_bps`,
  `cost_return_bps`, `net_unrealized_return_bps`, `round_trip_cost_bps`, `bar_range_bps`,
  `close_location`, `seconds_since_last_fill`, `utc_hour`, `utc_minute`, etc.
  Price (`close`) is not a basic operand, so declare it as an indicator like `{"id":"px","expr":"close"}`.
  The episode fill-event operands (`episode_fill_count`, `last_fill_price`, `seconds_since_last_fill`,
  `move_since_last_fill_bps`) read `0` while flat; for a cooldown use a `GLOBAL` state counter (Example 5).
- Window indicators read close only. `sma(volume, N)` is rejected; for a volume filter keep an average of `volume` in
  state (Example 5).
- `target`: `"hold"` (keep the current actual weight) or a 0~1 weight expression (`"1"`, `"0"`, `"0.5"`). The first
  rule from the top that is true is selected. Put exit rules before entry rules.
- `states[].scope`: `GLOBAL` (default, kept for the whole run) or `EPISODE` (reset to `initial` in cash state and on a new
  holding). `next` is a numeric expression.
- `role`: `ENTRY`, `EXIT`, `FILTER`, `CLASSIFICATION`, `ENTRY_QUOTA` (only the `state < positive integer constant` form).
- `signal_expiry`: `{"kind":"END_OF_RANGE"}` (default) or `{"kind":"DECISION_BARS","bars":N}`.
- Limits: 8 KiB and 512 tokens per expression, nesting depth 12. Identifiers are 1~64 chars starting with a letter/`_`;
  reserved words (`and`, `hold`, `position` etc.) and basic operand names cannot be used.

## Example 1. `compile_preview` — multi-timeframe and external-market indicators

KRW-ETH h1 decisions, KRW-BTC h4 trend filter. Exit rules go first.

```json
{
  "action": "compile_preview",
  "decision_interval": "h1",
  "spec": {
    "name": "ETH RSI dip with BTC trend filter",
    "description": "KRW-ETH h1 RSI dip entry, KRW-BTC h4 EMA trend filter, stop-loss and time exits first",
    "indicators": [
      {"id": "rsi14", "expr": "rsi(close, 14)"},
      {"id": "ema20", "expr": "ema(close, 20)"},
      {"id": "px", "expr": "close"},
      {"id": "btc_close_h4", "expr": "close(interval=h4, market=KRW-BTC)"},
      {"id": "btc_ema20_h4", "expr": "ema(close, 20, interval=h4, market=KRW-BTC)"}
    ],
    "rules": [
      {"id": "stop_loss", "role": "EXIT", "when": "position == LONG and liquidation_net_return_bps <= -150", "target": "0"},
      {"id": "time_exit", "role": "EXIT", "when": "in_position and held_bars >= 48", "target": "0"},
      {"id": "take_profit", "role": "EXIT", "when": "in_position and px > ema20 and rsi14 > 65", "target": "0"},
      {"id": "entry", "role": "ENTRY", "when": "is_cash and btc_close_h4 > btc_ema20_h4 and rsi14 < 35", "target": "1"}
    ],
    "fallback": "hold"
  }
}
```

```sh
backcraft call policy_write --request compile.json > compiled.json
```

Response (`definition` omitted):

```json
{"ast_metrics":{"indicator_count":5,"max_depth":3,"node_count":30,"rule_count":4,"state_count":0,"window_slots":54},
 "definition_digest":"a2262deb9c6001af7c20326c36a443bdb7c91df9c2bca3ed89f19716c012c599",
 "required_warmup":[{"source_interval":"h1","warmup_bars":20},
                    {"source_interval":"h4","source_market":"KRW-BTC","warmup_bars":20}],
 "static_warnings":[]}
```

In `definition`, the external indicator becomes the canonical form `{"id":"btc_ema20_h4","indicator":{"kind":"EMA","window":20},"source_interval":"h4","source_market":"KRW-BTC"}`.

Next step: check `static_warnings`, and apply the bar counts per `(market, interval)` in `required_warmup` to data
collection and backtest warmup (20 h4 bars are not 20 h1 bars). To save, go to example 2.

In another run using `states`, `ENTRY_QUOTA` and `signal_expiry` (`decision_interval:"m15"`),
`static_warnings` actually returned `UNUSED_INDICATOR` (indicator declared but unused) and
`EXIT_SHADOWED_BY_EARLIER_RULE` (exit rule shadowed by an earlier rule without a `position == CASH` guard).
Warnings do not block saving, but most are rule-order mistakes.

## Example 2. `create` — save the `compile_preview` result

```sh
python3 -c 'import json,sys; d=json.load(open("compiled.json")); json.dump({"action":"create","request_id":"skill-pw-create-eth-rsi-001","definition":d["definition"]}, sys.stdout)' \
  | backcraft call policy_write --request -
```

Response (summary):

```json
{"created_at":"2026-12-09T04:06:35.728Z","request_id":"skill-pw-create-eth-rsi-001",
 "snapshot":{"definition":{...},"family":"OTHER","origin":"USER","parent_revision_id":null,
   "reference":{"definition_digest":"a2262deb9c6001af7c20326c36a443bdb7c91df9c2bca3ed89f19716c012c599",
     "policy_id":"policy-350dc162a61670696c257558eaf824ed38a41ee114a0057db729aba01408c5b3",
     "revision_id":"policy-revision-caa50e3659ae2acaf788c968e888e46774e7993f1b8f796602bf77bee915bc18"},
   "revision_number":1}}
```

A BUILTIN policy writes the definition directly:

```json
{
  "action": "create",
  "request_id": "skill-pw-create-s2-001",
  "definition": {
    "schema_version": "1.0",
    "name": "S2 breakout 20/10",
    "description": "S2 breakout: enter on 20-bar high breakout, exit on 10-bar low breakdown",
    "program": {"kind": "BUILTIN", "strategy": {"kind": "S2", "entry_length": 20, "exit_length": 10}}
  }
}
```

The response's `snapshot.reference`: `policy_id` `policy-4de00c1b…`, `revision_id` `policy-revision-046b3aba…`, `revision_number` 1.

Next step: keep the three `snapshot.reference` values as is. For backtests go to `cli-plan_backtest.md`;
for real-time paper trading, `cli-paper_session_write.md`.

## Example 3. `revise` — new revision with the current head as parent

First read the current head's `revision_id` and full definition with MCP `policy_query` (`get`), copy the whole definition,
and change only the part to change.

```json
{
  "action": "revise",
  "request_id": "skill-pw-revise-s2-002",
  "policy_id": "policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9",
  "expected_parent_revision_id": "policy-revision-046b3aba2d54263bfb66c40316af2add2c2e0c0a68ffc83918a800afc7dd5393",
  "definition": {
    "schema_version": "1.0",
    "name": "S2 breakout 30/10",
    "description": "S2 breakout: enter on 30-bar high breakout, exit on 10-bar low breakdown",
    "program": {"kind": "BUILTIN", "strategy": {"kind": "S2", "entry_length": 30, "exit_length": 10}}
  }
}
```

Response (summary): `parent_revision_id` `policy-revision-046b3aba…`, `reference.revision_id`
`policy-revision-ea55192a516662ef2aecf34ceb14ee0d4f395d1f9666f69ec14d6394264fcc17`,
`definition_digest` `ab88deaf26baf2916d18aadaa2ab4e513faa2f54f1fe8c13aabf6a22a6aeee59`,
`revision_number` 2. Sending the same request again returns the same revision unchanged (exit code 0).

## Example 4. `preflight` → `sweep`

A SweepValue is not a number but `{"integer":20}` or `{"float":0.5}`. `mode` is
`{"kind":"grid","axes":{...}}` or `{"kind":"tuples","tuples":[{"entry_length":{"integer":20},"exit_length":{"integer":10}}]}`.

```json
{
  "action": "preflight",
  "request_id": "skill-pw-s2-preflight-001",
  "family": "S2",
  "template": {"kind": "S2", "entry_length": 20, "exit_length": 10},
  "mode": {"kind": "grid", "axes": {
    "entry_length": [{"integer": 20}, {"integer": 55}],
    "exit_length": [{"integer": 10}, {"integer": 20}]}}
}
```

Response: `{"candidate_count":4,"candidate_count_exact":true,"exact_tuple_count":4,"resource_admissible":true,"reject_reason":null,"estimated_event_count":0,...}`
(Called without `research`, market/fold/event estimates are 0.)

If asked to create as well, send it with only `action` changed to `"sweep"` and a new `request_id`. The response has
`plan.candidates[]` (parameters, digest), `plan.duplicates_suppressed`, `revisions[].reference`.
The 4 candidates were each created with a new `policy_id`. The `revisions[].reference` list becomes, as is,
the `policy_selections` of a `research_suite` template.

## Example 5. Re-entry cooldown and a volume filter with GLOBAL state

The episode fill-event operands (`episode_fill_count`, `last_fill_price`, `seconds_since_last_fill`,
`move_since_last_fill_bps`) describe the **open position only**. While flat they read `0`, never "time since the last
exit". So `is_cash and seconds_since_last_fill >= 2700` is never true, and `seconds_since_last_fill == 0 or ...`
is always true while flat: neither implements a cooldown. Count bars in a `GLOBAL` state instead. Rules read the state
value from the previous bar, and states only start updating once every indicator is warm.

```json
{"action":"compile_preview","decision_interval":"m1","spec":{
 "name":"cooldown demo","description":"re-entry only 16 bars after the last exit fill",
 "indicators":[{"id":"px","expr":"close"}],
 "states":[{"id":"bars_flat","initial":1000,"scope":"GLOBAL","next":"if(in_position, 0, min(bars_flat + 1, 1000))"}],
 "rules":[
  {"id":"time_exit","role":"EXIT","when":"in_position and held_bars >= 3","target":"0"},
  {"id":"entry","role":"ENTRY","when":"is_cash and bars_flat >= 15 and px > 0","target":"1"}],
 "fallback":"hold"}}
```

Response: `"static_warnings":[]`, `"required_warmup":[{"source_interval":"m1","warmup_bars":1}]`. In an actual KRW-BTC M1
backtest (2026-11-26 20:30-22:30 UTC) the buy fills were at 20:30, 20:51, 21:11, 21:30, 21:49, 22:08 and 22:27:
each re-entry came 16 bars after the last exit fill. The counter counts bars, not minutes; a minute with no trades
has no bar.

`sma`, `ema`, `rsi`, `z_score`, `roc` and the other window indicators read **close only** (`prior_high`/`prior_low`
read high/low); `sma(volume, 20)` is rejected with `indicator 'v20' (sma) only supports 'close' series, got 'volume'`.
The supported way to filter on volume is the raw `volume` (or `quote_turnover`) indicator with an average kept in
state. This EMA of prior bars (alpha `0.1`, about 19 bars) plus a bar counter that withholds the filter until the
average has settled:

```json
{"action":"compile_preview","decision_interval":"m1","spec":{
 "name":"volume spike demo","description":"enter when bar volume exceeds twice its state-held EMA of prior bars",
 "indicators":[{"id":"vol","expr":"volume"}],
 "states":[
  {"id":"vol_ema","initial":0,"scope":"GLOBAL","next":"if(vol_ema == 0, vol, vol_ema + (vol - vol_ema) * 0.1)"},
  {"id":"seen","initial":0,"scope":"GLOBAL","next":"min(seen + 1, 1000)"}],
 "rules":[
  {"id":"time_exit","role":"EXIT","when":"in_position and held_bars >= 3","target":"0"},
  {"id":"entry","role":"ENTRY","when":"is_cash and seen >= 30 and vol > 2 * vol_ema","target":"1"}],
 "fallback":"hold"}}
```

Response: `"static_warnings":[]`, `"required_warmup":[{"source_interval":"m1","warmup_bars":1}]`. The state does not
start before the evaluated range, so the first entry in the same backtest came at 21:01, 30 bars after the range
start. Because the rule reads the previous bar's `vol_ema`, the current bar is compared with an average of earlier
bars only.

## Common errors

Errors come as JSON on stderr with exit code 1, always `{"tool","code","error","hint"}`, where `code` is the JSON-RPC code for a protocol error such as a malformed request (-32602), `null` for a tool error. `hint.error_code` `CONTRACT_PARSE`
means the request did not match the schema and was rejected before execution; `hint.offending_field` names the field.

- `CONFLICT: policy head changed before revision` (`offending_field: expected_parent_revision_id`):
  another revision was created first. Read the latest head with `policy_query` (`get`), confirm the fields you meant to change
  are independent of the latest definition, then resend with a new `request_id`. If they conflict, show the user the difference.
- `CONFLICT: policy request id already has different normalized content`: you sent different content under an already used
  `request_id`. Use a new `request_id`.
- `unknown variant \`delete\`, expected one of \`create\`, \`revise\`, \`sweep\`, \`preflight\`, \`compile_preview\``:
  no such action. Policy deletion is the `resource_delete_preview`·`policy_delete_write` path.
- `unknown field \`policy_id\`, expected \`request_id\` or \`definition\``: you put a field the action does not have.
- `INVALID_CONFIG: rule:r:when: unknown identifier 'close' (declare it in indicators/states ...)`:
  price must also be declared as an indicator.
- `INVALID_CONFIG: indicator 'x' uses unknown indicator function 'vwap'`: see the supported function list.
- `RESOURCE_LIMIT: sweep would produce 400 distinct-candidate upper bound; limit is 32`: `sweep` was
  rejected. `preflight` of the same request returns, with exit code 0, `resource_admissible:false` and the same
  `reject_reason`. Reduce the axes or list candidates explicitly with `tuples`.
- `backcraft: CONTRACT_PARSE: ...`: the request file is not JSON (local error before sending to the server).

## When you need more schema

`backcraft tool-schema policy_write --action <name>`. Measured sizes: full 39,712 bytes, `create` 21,753,
`revise` 21,801, `sweep` 17,312, `preflight` 17,283, `compile_preview` 4,136. Most of the `create`/`revise`
schema is the canonical AST (`BoolExpr`, `NumericExpr`), so with `compile_preview` you do not need to read it.

## Safety rules

- Existing revisions and the runs that used them do not change. A modification is always a new revision.
- If asked only to save a policy, do not move on to collection, planning or execution.
- Express user-defined logic only in this DSL. Do not submit Python/Rust/SQL code.
- A policy using external `source_market` indicators needs the reference market and interval's evaluation range and
  warmup in the backtest datasets (otherwise `BLOCKED_DATA`). Paper shadow replay rejects such policies.
