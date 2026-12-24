# paper_review_query

Review one decision of a saved paper session: the recorded decision, rule and indicator audits, a
contract comparison, a candidate-policy shadow replay, or caller-declared counterfactuals. It pins the
saved prefix, so the same question gets the same answer as of save time.

Side effect: read. No polling, reconciliation, policy writes or order admission.

## Actions

| action | Required | Purpose |
|---|---|---|
| `decision` | `selection` | the saved event, signal, configuration, policy definition, source-bar receipt and data quality |
| `audit_rules` | `selection` | rebuild `RULES` conditions from the saved snapshot and check them against the record |
| `audit_indicators` | `selection`, `max_source_bars` (1..4096) | recompute indicators from retained source bars |
| `compare_contract` | `selection`, `contract` | compare caller-expected machine facts with saved facts |
| `shadow` | `request` | replay a candidate policy on the same saved prefix in a separate virtual account |
| `counterfactual` | `request` | evaluate caller-declared entry-opportunity scenarios in a virtual account |

`selection` is `{session_id, event_sequence, as_of_sequence, signal_id}`, read from
[`paper_session_query`](paper_session_query.md) `review_events`: its top-level `as_of_sequence`, the
event's `sequence`, and that event's `signals[].signal_id` (`null` only when there is one signal or
none; required when a `CANDLE_PROCESSED` event carries both a protection exit signal and a close
strategy signal).
Session state, lists and raw events belong to `paper_session_query`.

## Example

```json
{
  "action": "decision",
  "selection": {
    "session_id": "paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b",
    "event_sequence": 3,
    "as_of_sequence": 8,
    "signal_id": "signal-3b58e16cadf88df7c06bedaf4a6031c52bde6deabf710d6af3934fd033b1cd3e"
  }
}
```

```text
{"recorded_decision":{"constrained_action":"HOLD","condition_trace_capture":"CAPTURED",
   "condition_trace":[{"ast_path":"rule:entry:cond","engine_result":false,
     "evidence":{"comparison":"GT","kind":"COMPARISON","left":63443000.0,"right":63550000.0},"outcome":{"status":"FALSE"}},...]},
 "non_entry_observations":{"saved_outcome":"NO_ACTION","causal_rejection_attribution_available":false,"state_before":"CASH",...},
 "data_quality":{"condition_trace":"CAPTURED","source_provenance":"NOT_CAPTURED",
   "unavailable_reasons":["PROVIDER_FIRST_SEEN_NOT_REPORTED","PAPER_SCENARIO_DOES_NOT_ATTEST_LIVE_TRADEABILITY",...]},...}
```

## Notes

- Explain "why no entry" with the `evidence` of `condition_trace`. With
  `causal_rejection_attribution_available:false`, do not claim which condition was decisive.
  `unavailable_reasons` means unknown, not "no problem".
- Audits report `VERIFIED`, `UNSUPPORTED`, `INSUFFICIENT_EVIDENCE`, `CONTRADICTION` and so on; report
  the status as is and never turn `UNSUPPORTED` or `INSUFFICIENT_EVIDENCE` into pass or fail.
  Rule/indicator audits evaluate strategy signals (skipping `backcraft-protection-oco-v1` protection
  exit signals), and `shadow` replays with the session's configured `protection` policy. Policies
  that read another market are `UNSUPPORTED` for audits.
- `compare_contract`: `contract` is `{"approval_evidence_origin":"CALLER_DECLARED","expected":[…],"observed":[]}`.
  Send `observed` empty; the server fills it from storage. Fact kinds: `POLICY_REVISION` (`reference`),
  `DECISION_INTERVAL` / `EXECUTION_INTERVAL` (`interval`), `COLLECTION_CADENCE` (`interval`,
  `cadence_seconds`), `AUTOMATION_RISK` (`policy`). `approval_evidence_origin` is a caller declaration,
  never an approval fact.
- `shadow`: `request` is `{session_id, market, expected_session_sequence, cutoff,
  expected_baseline_policy_ref, candidate_policy_ref}`. `expected_session_sequence` is the session's
  latest `sequence`, `cutoff` that market's `last_finalized_candle_at`, and the baseline must equal the
  session policy exactly. The candidate warms up as a session running it would; one that would still be
  waiting gets `INSUFFICIENT_WARMUP` instead of a report. With few `paired_decisions`, do not read
  `equity_delta` as a performance difference. Shadow changes nothing (`"promotion_applied":false`,
  `"real_orders_emitted":0`). Policies that read another market are rejected.
- `counterfactual`: `request` is `{candidates: 1..32, variants: 1..8}`. Each candidate needs
  `source_session_id`, `source_configuration`, `source_event`, `source_signal_id`, `declaration`
  (`{"kind":"CALLER_DECLARED_SCENARIO", scenario_id, role:"ENTRY_OPPORTUNITY", declared_by, rationale}`),
  `bars` (all completed decision and execution bars, at most 4,096) and `evidence`. Each variant needs
  `variant_id`, `policy` (the whole frozen revision), `initial_capital`, `capital_mode`, `risk`, `costs`,
  `execution`, `decision_interval`, `execution_resolution`, `latency_ms`, `market_rules`, `pit_policy`
  and `exit:{hold_decision_bars, valuation_bars_after_exit}` (each at most 256). The result is
  hypothetical P&L, not fills. No end-to-end example has been recorded.

## Errors

- `INVALID_CONFIG: paper review cursor exceeds saved sequence range`: use `review_events`' `as_of_sequence`.
- `INVALID_CONFIG: source review limit must be in 1..=4096`
- `INVALID_CONFIG: paper comparison observed facts are resolved from storage; pass an empty observed array`
- `INSUFFICIENT_WARMUP: candidate policy needs N contiguous completed H1 decision bars …` (shadow):
  choose a candidate with a shorter warm-up.

Schema: [`schema/tools/paper_review_query.json`](schema/tools/paper_review_query.json),
or `backcraft tool-schema paper_review_query --action <name>`.
