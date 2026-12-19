# `paper_review_query` — CLI usage

`paper_review_query` reviews one decision of a saved paper-trading (paper) session (read-only; it does not
change session state). It pins the saved prefix so the same question gets the same answer, and every result is a
fact as of save time. First read a pinned page with MCP `paper_session_query` `review_events` to get
`event_sequence`, `as_of_sequence` and `signal_id`, then call this tool with them. Session state, lists,
raw events and request receipts belong to MCP `paper_session_query` (`list`/`get`/`events`/`review_events`/`request`).
This tool has only the six actions below.

Not on the public MCP list. Run it with `backcraft call paper_review_query --request <file | ->`.

## Actions

| action | Required fields | Content |
|---|---|---|
| `decision` | `selection` | Saved event, signal, configuration, policy definition, source-bar receipt and data quality in one call |
| `audit_rules` | `selection` | Reconstructs RULES policy conditions from the saved snapshot and checks them against the record |
| `audit_indicators` | `selection`, `max_source_bars` (1~4,096) | Recomputes indicators from retained source bars and checks them against the record |
| `compare_contract` | `selection`, `contract` | Compares caller-expected machine facts (policy revision, decision/execution interval, collection cadence, automation risk limits) with saved facts |
| `shadow` | `request` | Independently replays a candidate policy on the same saved prefix and compares decisions and fills with the baseline (session) policy |
| `counterfactual` | `request` | Evaluates caller-declared entry-opportunity scenarios in a virtual account |

`selection` = `{session_id, event_sequence, as_of_sequence, signal_id}`.
- `as_of_sequence`: end of the saved prefix to pin. Use the top-level `as_of_sequence` of the `review_events` response as-is.
- `event_sequence`: the `sequence` of the event to inspect. `signal_id`: that event's `signals[].signal_id` (`null` if
  there is exactly one signal or none).

## Example 0. Pick the target (`paper_session_query`, also on MCP)

```sh
echo '{"action":"review_events","session_id":"paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b","after_sequence":null,"as_of_sequence":null,"limit":3}' \
  | backcraft call paper_session_query --request -
```

Actual response (summary): `"as_of_sequence":8`, `page.total_count` 8, `page.next_cursor {"sequence":3}`,
`page.items[]` are `{sequence, kind:"CANDLE_PROCESSED", candle, signals[], orders[], fills[], account_marks[]}`.
Signal at `sequence` 3: `signal_id` `signal-3b58e16c…`, `outcome` `NO_ACTION`, `reasons ["HOLD_STATE","NO_ACTION"]`.

## Example 1. `decision`

```json
{"action":"decision",
 "selection":{"session_id":"paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b",
              "event_sequence":3,"as_of_sequence":8,
              "signal_id":"signal-3b58e16cadf88df7c06bedaf4a6031c52bde6deabf710d6af3934fd033b1cd3e"}}
```

```sh
backcraft call paper_review_query --request decision.json
```

Top-level keys of the actual response: `configuration`, `data_quality`, `event`, `non_entry_observations`,
`original_event_digest`, `policy`, `recorded_decision`, `schema_version`, `selected_signal_id`,
`selection`, `source_observations`. Key values (summary):

```json
{"recorded_decision":{"constrained_action":"HOLD","condition_trace_capture":"CAPTURED",
   "condition_trace":[{"ast_path":"builtin:entry:close_gt_prior_entry_high","engine_result":false,
     "evidence":{"comparison":"GT","kind":"COMPARISON","left":63443000.0,"right":63550000.0},"outcome":{"status":"FALSE"}}, "..."]},
 "non_entry_observations":{"saved_outcome":"NO_ACTION","saved_reasons":["HOLD_STATE","NO_ACTION"],
   "roles_not_declared":true,"causal_rejection_attribution_available":false,"state_before":"CASH"},
 "data_quality":{"condition_trace":"CAPTURED","source_provenance":"NOT_CAPTURED","realtime_tradable":null,
   "unavailable_reasons":["PROVIDER_FIRST_SEEN_NOT_REPORTED","PAPER_SCENARIO_DOES_NOT_ATTEST_LIVE_TRADEABILITY","SOURCE_PROVENANCE_NOT_CAPTURED"]}}
```

Next step: explain "why no entry" with the `evidence` (left/right values) of `condition_trace`.
With `causal_rejection_attribution_available:false`, do not assert which condition was decisive.
`unavailable_reasons` means "unknown", not "no problem".

## Example 2. `audit_rules` and `audit_indicators`

Use the same `selection` as `decision` with `"action":"audit_rules"`, or with `"action":"audit_indicators"` and
`"max_source_bars":64`. The policy of the session above is `BUILTIN` S2, so the actual result of both was
`"status":"UNSUPPORTED"`, `diagnostics:[{"code":"BUILTIN_POLICY_UNSUPPORTED","path":"policy.program"}]`
(`basis` `RECONSTRUCTED_FROM_SAVED_SNAPSHOT` and `RECOMPUTED_FROM_RETAINED_SOURCE_BARS` respectively).

Actually executed on an m1 session of a single-market `RULES` policy (`px`=close, `sma5`=sma(close,5)):

```json
{"action":"audit_indicators","max_source_bars":64,
 "selection":{"session_id":"paper-session-d12330c6c7322690955751b36337a3d24a91fa87adfe6c6c8fae1b1549e53f46",
              "event_sequence":2,"as_of_sequence":4,
              "signal_id":"signal-b5fdbfd99c9eda4466098b4765bc5e698a7b653f7386419e4d6b794fb39ad6a5"}}
```

Response `report`: `{"kind":"SOURCE_INDICATOR_AUDIT","basis":"RECOMPUTED_FROM_RETAINED_SOURCE_BARS","status":"VERIFIED","diagnostics":[],"residuals":[{"path":"indicators.px","expected":63620000.0,"recomputed":63620000.0,"absolute_difference":0.0,"tolerance":0.006362000001000001},{"path":"indicators.sma5","expected":63613400.0,"recomputed":63613400.0,"absolute_difference":0.0,"tolerance":0.0063613400010000005}]}`.

`audit_rules` with the same `selection` gave `"status":"INSUFFICIENT_EVIDENCE"`, `diagnostics:[{"code":"MISSING_REQUIRED_EVIDENCE","path":"saved_decision_context"}]`.
Report the status value (`VERIFIED`, `UNSUPPORTED`, `INSUFFICIENT_EVIDENCE`, `CONTRADICTION` etc.) as-is;
do not turn `UNSUPPORTED` or `INSUFFICIENT_EVIDENCE` into pass or fail. Indicator audit of an external
`source_market` policy is `UNSUPPORTED`.

## Example 3. `compare_contract`

The server fills `observed` from storage, so send an empty array.

```json
{"action":"compare_contract",
 "selection":{"session_id":"paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b","event_sequence":3,"as_of_sequence":8,"signal_id":"signal-3b58e16cadf88df7c06bedaf4a6031c52bde6deabf710d6af3934fd033b1cd3e"},
 "contract":{"approval_evidence_origin":"CALLER_DECLARED",
   "expected":[
     {"kind":"POLICY_REVISION","reference":{"policy_id":"policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9","revision_id":"policy-revision-d473913dde6ecf79d024f4b17ccc89ad5a8e3c3a88652a1c8412dbfc56748d39","definition_digest":"939ad37d4df8322948b8a545c208e22c8b1339fbe0f759756524065a85d951fb"}},
     {"kind":"DECISION_INTERVAL","interval":"h1"}],
   "observed":[]}}
```

Actual response `report`: `{"kind":"MACHINE_CONTRACT_COMPARISON","basis":"COMPARED_EXPLICIT_MACHINE_FACTS","status":"CONTRADICTION","diagnostics":[{"code":"MACHINE_FACT_MISMATCH","path":"decision_interval"}],"approval_evidence_origin":"CALLER_DECLARED",...}`
(the session is `m1` but `h1` was expected). `approval_evidence_origin` is only a caller declaration and is not
recorded as an approval fact. Fact kinds: `POLICY_REVISION`, `DECISION_INTERVAL`, `EXECUTION_INTERVAL`,
`COLLECTION_CADENCE` (`interval`, `cadence_seconds`), `AUTOMATION_RISK` (`policy`).

## Example 4. `shadow`

`expected_session_sequence` is the `sequence` from the latest `paper_session_query` `get`; `cutoff` is that market's
`last_finalized_candle_at`. The baseline policy must match the session policy exactly.

```json
{"action":"shadow","request":{
  "session_id":"paper-session-277bfb6ca2da4fefa7ea263e53f67c6949b50b93262604632753bfd35e281f8b",
  "market":"KRW-BTC","expected_session_sequence":9,"cutoff":"2026-12-09T03:43:00Z",
  "expected_baseline_policy_ref":{"policy_id":"policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9","revision_id":"policy-revision-d473913dde6ecf79d024f4b17ccc89ad5a8e3c3a88652a1c8412dbfc56748d39","definition_digest":"939ad37d4df8322948b8a545c208e22c8b1339fbe0f759756524065a85d951fb"},
  "candidate_policy_ref":{"policy_id":"policy-4de00c1b7c2d908950acb5bd017aec41f4f064045962a01c2f917d9973b265b9","revision_id":"policy-revision-8aaa01cd7fc6a4d91b22fe258782bd1630da0b79d07cc3f2211bbd3caae8d9b1","definition_digest":"1c7964b654a330a4f98dad02e0903e444eaeb68b6c17b490eb57a2f71bf0ac50"}}}
```

Actual response (summary): `"promotion_applied":false,"real_orders_emitted":0`,
`differences {"baseline_decisions":8,"candidate_decisions":0,"paired_decisions":0,"decision_disagreements":8,"equity_delta":"1771.5386142900000000","cumulative_fee_delta":"-499.710634290000",...}`,
`baseline.source` `OBSERVED_PERSISTED_PAPER` (1 fill), `candidate.source` `INDEPENDENT_CANDIDATE_REPLAY`,
`decision_differences[]` holds baseline and candidate results per decision time.

In this run the candidate made no decisions (`candidate_decisions:0`, `paired_decisions:0`). The run was recorded
before a fix: the candidate now warms up the way a session running it would. It uses the completed bars, including
source-interval bars, that closed at or before the session start and were stored by the time the session read its
first decision bar, even when they were stored after the start. A candidate that session would still be waiting on
returns an `INSUFFICIENT_WARMUP` error instead of a report (see Common errors). The cut-off for stored bars and their
revisions comes from the baseline session's first decision, so for a candidate with a shorter warm-up than the
baseline, revisions stored before that time are still visible to the shadow.
When `paired_decisions` is low, do not read `equity_delta` as a performance difference. Compare only when there are enough paired decisions.
shadow does not change the session policy and creates no orders. External `source_market` policies are rejected.

## `counterfactual`

Not executed while writing this document. The request is `{candidates:[1~32], variants:[1~8]}`; for each candidate
the caller must supply all of `source_session_id`, `source_configuration` (session start configuration), `source_event` (the whole saved event),
`source_signal_id`, `declaration` (`{"kind":"CALLER_DECLARED_SCENARIO", scenario_id, role:"ENTRY_OPPORTUNITY", declared_by, rationale}`),
`bars` (all completed bars of the decision and execution intervals, at most 4,096 per candidate) and `evidence`.
A variant is `variant_id`, `policy` (the whole frozen revision), `initial_capital`, `capital_mode`, `risk`,
`costs`, `execution`, `decision_interval`, `execution_resolution`, `latency_ms`, `market_rules`,
`pit_policy`, `exit:{hold_decision_bars, valuation_bars_after_exit}` (each at most 256). This document did not
confirm a path to obtain source-bar objects as-is from a tool, so no example is included. The result is hypothetical
PnL of an independent virtual account, not real fills.

## Common errors

- `INVALID_CONFIG: paper review cursor exceeds saved sequence range`: `as_of_sequence` is beyond the saved range.
  Use the `as_of_sequence` from `review_events`.
- `INVALID_CONFIG: source review limit must be in 1..=4096` (`code -32602`): `max_source_bars` out of range.
- `INVALID_CONFIG: paper comparison observed facts are resolved from storage; pass an empty observed array`.
- `{"error":"missing field \`source_session_id\`","hint":{"error_code":"CONTRACT_PARSE","offending_field":"source_session_id",...}}`: the counterfactual candidate object is empty.
- `INSUFFICIENT_WARMUP: candidate policy needs N contiguous completed H1 decision bars ending at the last boundary at or
  before the PAPER session start; warmed M ...` (shadow; or `needs N completed M15 source bars ...`): the history saved before
  the session start is too short, or has a gap, for the candidate's indicators. A session running that candidate would
  still be waiting, so there are no decisions to compare. Choose a candidate with a shorter warm-up.
- This tool has no actions like `list`/`get`/`events`. Those belong to `paper_session_query`.

## When you need more schema

`backcraft tool-schema paper_review_query --action <name>`: `decision` 865, `audit_rules` 868,
`audit_indicators` 925, `counterfactual` 877, `shadow` 1,909, `compare_contract` 4,552 bytes (whole 8,434).

## Safety rules

- Read-only. Changing the session policy or stopping the session based on results is a separate step on user instruction.
- Do not report paper results as live-account performance. shadow and counterfactual are hypothetical replays.
