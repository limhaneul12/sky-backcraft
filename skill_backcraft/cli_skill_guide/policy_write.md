# policy_write

Create immutable policy revisions. `create` makes a policy and revision 1, `revise` adds a revision,
`sweep` creates one policy per parameter candidate. `preflight` and `compile_preview` store nothing.
Existing revisions and the runs that used them never change.

Side effect: write.

The reply's `reference` `{policy_id, revision_id, definition_digest}` goes verbatim into
`plan_backtest` `policy_selections`, `paper_session_write` `policy_ref` and `research_suite` templates.

## Actions

| action | Required | Purpose |
|---|---|---|
| `compile_preview` | `spec` (+ optional `decision_interval`) | compile the compact DSL to a canonical `PolicyDefinition`, required warm-up and static lints; stores nothing |
| `create` | `request_id`, `definition` | new policy and revision 1 |
| `revise` | `request_id`, `policy_id`, `expected_parent_revision_id`, `definition` | new revision; `CONFLICT` unless the parent is the current head |
| `preflight` | `request_id`, `rules_template`, `mode` (+ optional `decision_interval`, `research`) | count sweep candidates and size; stores nothing |
| `sweep` | as `preflight` | one policy per distinct candidate, at most 32; identical parameters reuse the existing policy |

- `definition.schema_version` is `"1.0"`; `program.kind` is `RULES`.
- Never hand-write a `RULES` AST. Send the `definition` that `compile_preview` returned; `create` then
  returns the same `definition_digest`.
- A user policy's `family` reads back as `OTHER`.

## Example

```json
{
  "action": "compile_preview",
  "decision_interval": "h1",
  "spec": {
    "name": "ETH RSI dip with BTC trend filter",
    "description": "KRW-ETH h1 RSI dip entry, KRW-BTC h4 EMA trend filter, exits first",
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

Reply (`definition` omitted):

```text
{"ast_metrics":{"indicator_count":5,"max_depth":3,"node_count":30,"rule_count":4,...},
 "definition_digest":"a2262deb…",
 "required_warmup":[{"source_interval":"h1","warmup_bars":20},
                    {"source_interval":"h4","source_market":"KRW-BTC","warmup_bars":20}],
 "static_warnings":[]}
```

Save it with `create`, passing the compiled definition unchanged:

```sh
python3 -c 'import json,sys; d=json.load(open("compiled.json")); json.dump({"action":"create","request_id":"pw-create-001","definition":d["definition"]}, sys.stdout)' \
  | backcraft call policy_write --request -
```

`revise`: read the head with `policy_query` `get`, copy the whole definition, change only what should
change, and send it with `policy_id` and `expected_parent_revision_id` set to the head revision.

`preflight` / `sweep`: supply a custom compact `RULES` template (`rules_template` with `${param}` placeholders, plus optional `decision_interval`). `mode` is `{"kind":"grid","axes":{"win":[{"integer":12},{"integer":24}]}}` or `{"kind":"tuples","tuples":[{"win":{"integer":12},"z_min":{"float":1.0}}]}`. Sweep values are tagged (`{"integer":20}`, `{"float":0.5}`), not bare numbers. `sweep` returns `plan.candidates[]`, `plan.duplicates_suppressed` and `revisions[].reference`; that reference list is a ready `research_suite` candidate list.

Custom `RULES` `preflight` example with `${param}` placeholders, `vwap`, and `quote_turnover` z-score:

```json
{
  "action": "preflight",
  "request_id": "pw-rules-sweep-001",
  "decision_interval": "h1",
  "rules_template": {
    "name": "Volume breakout ${win}",
    "description": "Custom RULES sweep with quote_turnover filter and vwap",
    "indicators": [
      {"id": "px", "expr": "close"},
      {"id": "vwap_n", "expr": "vwap(${win})"},
      {"id": "turn_z", "expr": "z_score(quote_turnover, ${win})"}
    ],
    "rules": [
      {"id": "exit", "role": "EXIT", "when": "in_position and px < vwap_n", "target": "0"},
      {"id": "entry", "role": "ENTRY", "when": "is_cash and px > vwap_n and turn_z > ${z_min}", "target": "1"}
    ],
    "fallback": "hold"
  },
  "mode": {
    "kind": "grid",
    "axes": {
      "win": [{"integer": 12}, {"integer": 24}],
      "z_min": [{"float": 1.0}, {"float": 1.5}]
    }
  }
}
```

## Compact DSL (`compile_preview.spec`)

- `name` and `rules` and `fallback` are required; `description`, `indicators:[{id, expr}]`,
  `states:[{id, initial, scope, next}]`, `signal_expiry` are optional.
- Indicators: raw series `close`, `open`, `high`, `low`, `volume`, `quote_turnover`;
  series-taking window indicators `sma|ema|rsi|sample_vol|annual_vol|z_score|roc|drawdown_from_high(series, N)`
  and `bollinger_upper|lower|bandwidth|percent_b(series, N, k)` and `macd_line(series, fast, slow)` /
  `macd_signal|macd_histogram(series, fast, slow, signal)`, where `series` is any of `open`, `high`,
  `low`, `close`, `volume`, `quote_turnover` (omitted defaults to `close`); OHLCV rolling indicators
  `prior_high(N)`, `prior_low(N)`, `atr(N)`, and `vwap(N)` (volume-weighted average price over `N`
  completed bars). Keyword arguments `interval=h4` and `market=KRW-BTC` come after positional ones.
  Example: `sma(volume, 20)`, `z_score(quote_turnover, 20)`, `vwap(20, interval=h1)`.
- Expressions: `> >= < <= ==`, `and or not` (or `&& || !`), `+ - * /`, `min`, `max`, `abs`,
  `clamp(x,lo,hi)`, `if(c,a,b)`, `crosses_above(a,b)`, `crosses_below(a,b)`, `position == LONG|CASH`,
  `in_position`, `is_long`, `is_cash`.
- Built-in operands need no declaration: `held_bars`, `held_seconds`, `actual_weight`, `actual_qty`,
  `entry_price`, `unrealized_return_bps`, `trailing_drawdown_bps`, `liquidation_net_return_bps`,
  `cost_return_bps`, `net_unrealized_return_bps`, `round_trip_cost_bps`, `bar_range_bps`,
  `close_location`, `seconds_since_last_fill`, `utc_hour`, `utc_minute` and others. Price is not one:
  declare `{"id":"px","expr":"close"}`.
- `target` is `"hold"` or a 0..1 weight expression. The first true rule from the top wins, so put exit
  rules before entry rules.
- `role`: `ENTRY`, `EXIT`, `FILTER`, `CLASSIFICATION`, `ENTRY_QUOTA` (only `state < positive integer`).
- `states[].scope`: `GLOBAL` (default, whole run) or `EPISODE` (reset when flat and on a new holding).
  Rules read a state's value from the previous bar. States start updating once every indicator is warm.
- `signal_expiry`: `{"kind":"END_OF_RANGE"}` (default) or `{"kind":"DECISION_BARS","bars":N}`.
- Limits: definition up to 256 KiB; compiled AST up to 512 nodes, depth 20, 48 indicators, 48 rules,
  24 state slots, 60,000 aggregate window slots; compact expression up to 8 KiB / 512 tokens / nesting
  depth 12; identifiers 1..64 characters starting with a letter or `_`, not a reserved word or operand name.
- The fill-event operands (`episode_fill_count`, `last_fill_price`, `seconds_since_last_fill`,
  `move_since_last_fill_bps`) describe the open position and read `0` while flat. They cannot express a
  re-entry cooldown. Count bars in a `GLOBAL` state instead:
  `{"id":"bars_flat","initial":1000,"scope":"GLOBAL","next":"if(in_position, 0, min(bars_flat + 1, 1000))"}`
  with entry `is_cash and bars_flat >= 15`. The counter counts bars; a minute with no trades has no bar.
- Apply `required_warmup` per `(market, interval)` to collection and backtests. `static_warnings` such
  as `UNUSED_INDICATOR` and `EXIT_SHADOWED_BY_EARLIER_RULE` do not block saving, but most are rule-order
  mistakes.

## Errors

- `CONFLICT: policy head changed before revision` (`offending_field: expected_parent_revision_id`):
  re-read the head, check that the change still applies, resend with a new `request_id`.
- `CONFLICT: policy request id already has different normalized content`: use a new `request_id`.
- `unknown variant delete …`: deletion is `resource_delete_preview` or `policy_delete_write`.
- `INVALID_CONFIG: rule:r:when: unknown identifier 'close'`: declare price as an indicator.
- `RESOURCE_LIMIT: sweep would produce 400 distinct-candidate upper bound; limit is 32`: `preflight`
  of the same request answers `resource_admissible:false` with exit 0. Reduce the axes or use `tuples`.

## Rules

- A change is always a new revision. If asked only to save a policy, stop there.
- User logic is expressed only in this DSL, never as code.
- A policy that reads another market (`source_market`) needs that market and interval, with warm-up, in
  the backtest datasets; paper shadow replay rejects such policies.

Schema: [`schema/tools/policy_write.json`](schema/tools/policy_write.json). With
`compile_preview` you do not need the large `create`/`revise` AST schema.
