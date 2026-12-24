# paper_session_query

Read paper-session start options, sessions, request receipts and events. `review_events` returns saved
facts only and is the input of [`paper_review_query`](paper_review_query.md).

Side effect: write, as `backcraft tools` marks it: `list`, `get` and `events` may advance paper
processing. `start_options`, `review_events` and `request` only read saved facts.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `start_options` | none | startable intervals, limits and policy options (`policy_options[].supported`, `unavailable_reason`) |
| `list` | `limit`, `cursor` | sessions |
| `get` | `session_id` | state, `sequence`, optional `orderbook_execution` and `protection`, per-market cash, quantity, freshness and verification |
| `events` | `session_id`, `limit`, `cursor` | raw events |
| `review_events` | `session_id`, `as_of_sequence`, `limit`, `cursor` | a pinned prefix of saved events with the original configuration; no feed polling, reconciliation or policy evaluation |
| `request` | `request_id` | the receipt of one `paper_session_write` request |

## Example

```json
{"action": "review_events", "session_id": "paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b", "limit": 3}
```

```text
{"as_of_sequence":8,"page":{"items":[{"sequence":3,"kind":"CANDLE_PROCESSED","candle":{...},
 "signals":[{"signal_id":"signal-3b58…","outcome":"NO_ACTION","reasons":["HOLD_STATE","NO_ACTION"]}],
 "orders":[],"fills":[],"account_marks":[...]},...],"total_count":8,"next_cursor":{"sequence":3,...}}}
```

## Notes

- `review_events`: send `next_cursor` unchanged; it carries the `as_of_sequence` fence, so nothing else
  is needed (an explicit `as_of_sequence` must match it). Pages are cut at 128 KiB, so fewer items than
  `limit` with a `next_cursor` is normal. Closed episodes on a page are explained in `episode_exits`
  (closing signal, `strategy_exit_rule_id`) even when that signal is on another page.
- Use the top-level `as_of_sequence`, an event's `sequence` and its `signals[].signal_id` as the
  `selection` of `paper_review_query` (when `protection` triggers on a bar that also evaluates a close
  strategy decision, `signals[]` holds two entries—pass the exact `signal_id`, not `null`).
- `start_options` limits: 8 active sessions, 20 markets per session, 199 recovery bars per market
  interval.
- After a lost `paper_session_write` reply, read its receipt with `request`.

Schema: [`schema/tools/paper_session_query.json`](schema/tools/paper_session_query.json).
