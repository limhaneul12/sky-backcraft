# decision_analysis_query

Complete period decision counts, the matching saved decisions, one decision's original explanation, or
a comparison with the previous or another selected decision, for one saved session and an immutable
policy identity.

Side effect: read. No AI, replay, polling, reconciliation or order effects.

## Actions

| action | Required | Purpose |
|---|---|---|
| `overview` | `population` | decision counts for the period, plus the selection fence follow-ups need |
| `decisions` | `selection` (+ `filter`, `page`) | the matching saved decisions |
| `decision` | `selection`, `decision_id` (+ `detail`) | one decision; `detail:"trace"` (default) has condition rows, `"summary"` omits them |
| `compare` | `selection`, `decision_id`, `against` | compare with `{"kind":"previous"}` or `{"kind":"selected","selection":…,"decision_id":…}` |

- `population` is `{source, period, market?, policy_ref?}`; `source` is
  `{"family":"paper","session_id":…}`; `period` is `{start, end}` UTC.
- `selection` is `{population, fence}`, with the `fence` the `overview` reply returned. Changed saved
  evidence needs a new `overview`.
- A paper `decision_id` is `{"family":"paper","event_sequence":N,"signal_id":"…"}`.
- `page` is `{limit, cursor}`; send `page.next_cursor` back as `cursor`.

## Example

```json
{
  "action": "overview",
  "population": {
    "source": {"family": "paper", "session_id": "paper-session-example"},
    "period": {"start": "2026-11-01T00:00:00Z", "end": "2026-11-02T00:00:00Z"}
  }
}
```

## Notes

- The CLI serves the `paper` family only. The `automation` family (LIVE and mock strategy sessions)
  needs the private trading-read grant and is refused here.
- Missing trace data stays unknown; do not infer the missing rows.

Schema: [`schema/tools/decision_analysis_query.json`](schema/tools/decision_analysis_query.json).
