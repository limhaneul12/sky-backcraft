# Saved paper review extensions — 2026-10-20

This additive source contract implements the remaining observation and independent
analysis capabilities requested after the original v3 delivery. It does not change
the original session, policy definitions, event prefix or trading control. Deployment
and consumer acceptance must be reported separately from source and fixture checks.

## Read-only MCP

`paper_review_query` uses the existing DatabaseOwner and the existing bounded saved
review budget. It never polls a feed, reconciles a session, admits an order or writes
policy/session facts. CPU calculations run outside the async executor and SQLite
owner. Canonical serialized requests and responses are limited to 512 KiB; indicator reads are limited
to 1–4096 retained bars across the selected sources. Resource overflow is explicit.

Select a saved event and its inclusive prefix. Multi-signal events require an
explicit `signal_id`; no signal is implicitly selected from several candidates.

```json
{"action":"decision","selection":{"session_id":"paper-session-example","event_sequence":17,"as_of_sequence":100,"signal_id":null}}
```

The response contains the original event, exact frozen policy and session settings,
original event digest, saved source identities and separately labelled read-time
provenance. `provider_first_seen_at_utc` stays null because a retained local receipt
does not attest first-ever provider visibility. `first_retained_receipt` is the
earliest retained local receipt whose fetched and persisted clocks are at or
before the saved `source_event_at` processing clock (`receipt_cutoff_utc`). This
is relative to retained rows and does not attest the storage commit clock or
provider first-ever visibility. `realtime_tradable` stays
null: historical virtual execution does not grant live trading admission.

New Rules evaluations capture `condition_trace` along the actual short-circuit
path. Outcomes distinguish TRUE/FALSE/UNKNOWN/NOT_EVALUATED, and `engine_result`
separately preserves the operational boolean. An unavailable initial cross sample
remains operationally false while its observation is UNKNOWN. Bookkeeping for
cross history is not represented as predicate execution. Explicit policy
`condition_roles` bind semantic roles to validated AST paths; undeclared roles stay
UNSPECIFIED. Empty metadata is omitted, preserving existing policy digests.

Every condition item has a typed scope: `RULE_CONDITION`, `STATE_TRANSITION`,
`RULE_TARGET` or `FALLBACK_TARGET`. State and target/fallback guards are observed
on their existing evaluation pass; their roles remain UNSPECIFIED. Skipped target
guards are NOT_EVALUATED with RuleNotMatched/PriorRuleMatched provenance.
Observational uncertainty propagates through NOT, compound conditions and reached
numeric If guards. A known false AND input or true OR input can determine the
result; other unknown dependencies remain UNKNOWN. The engine's original boolean,
short-circuit, state updates and selected target remain unchanged.

`non_entry_observations` retains saved outcome/reasons/state and explicitly declared
entry/filter condition observations. It does not claim that every false OR leaf
caused a rejection or that every NO_ACTION was a missed buy. Causal rejection
attribution is unavailable unless separately established.

New indicator provenance records evaluator-start origin, source interval/warmup,
anchor/count, rolling digest and a bounded recent identity tail. A legacy checkpoint
with incomplete capture remains NOT_CAPTURED/PARTIAL_CAPTURE. The recent tail alone
does not establish complete seed history. Old events remain exactly as saved.

## Independent audits

```json
{"action":"audit_rules","selection":{"session_id":"paper-session-example","event_sequence":17,"as_of_sequence":100}}
```

```json
{"action":"audit_indicators","selection":{"session_id":"paper-session-example","event_sequence":17,"as_of_sequence":100},"max_source_bars":4096}
```

SNAPSHOT_RULE_AUDIT independently reconstructs ordered Rules expressions, state
updates, matched rule and target from saved context. It does not invoke the
production evaluator as its oracle or certify the historical trace vectors.
Cross operators require exact adjacent saved operands; held-bar/evidence inputs
are required when referenced. Missing facts are INSUFFICIENT_EVIDENCE. Builtin
programs and unsupported arithmetic are explicitly UNSUPPORTED.

SOURCE_INDICATOR_AUDIT independently computes supported OHLCV/turnover, SMA, seeded
EMA, Wilder RSI, volatility and prior high/low formulas. Source bars must match
market/interval/cutoff and be complete for the formula. Recursive EMA/RSI require
the original seed; an arbitrary retained suffix is insufficient. Multi-timeframe
closure is explicit. Each response binds the report to the selected session/event/cutoff and original
event digest. Reports include numeric residuals/tolerances and immutable
evidence/result digests. VERIFIED means agreement within that declared scope.

The auditors share the existing typed AST, identity validation and economic units;
they implement their own numeric/rule/indicator calculations. Those shared schema
checks are not an independent oracle for the original evaluator's implementation.
`kind` and `basis` accompany every report. Exact target-weight differences use
decimal-string residuals; indicator/state calculations retain explicit f64 tolerances.

Content identities use the existing SHA-256 `ContentHash` contract. Structured
identities hash the serde JSON projection, preserving array order, exact decimal
strings, and the contract's null/omitted-field semantics. The wrapper's
`original_event_digest` hashes the original stored event JSON bytes; a counterfactual
structured source-event digest is a different projection and is labelled separately.
Changing any covered input changes the structured identity. Empty role metadata
is omitted and therefore preserves an old policy definition's hash.

```json
{"action":"compare_contract","selection":{"session_id":"paper-session-example","event_sequence":17,"as_of_sequence":100},"contract":{"approval_evidence_origin":"CALLER_DECLARED","expected":[{"kind":"DECISION_INTERVAL","interval":"h1"}],"observed":[]}}
```

Observed policy and decision/execution intervals come from saved configuration.
Collection polling cadence is not inferred from candle width. Paper does not
provide automation risk facts; absent requested facts remain insufficient.
Caller-declared expectations do not constitute verified human approval.

## Event-linked counterfactual analysis

The `counterfactual` action accepts explicit caller-declared candidates and frozen
variants. Each candidate links the original session/config/event/signal/state mark,
bar evidence and declaration through content identities. Storage validates supplied
facts against the saved originals before analysis. No operational policy is created.
Variant policy definitions must have valid frozen digests; an existing registered
reference cannot be aliased to different snapshot metadata.

The supported simulation uses independent capital per candidate and variant,
completed causal input bars, NextBarOpen execution with zero latency, exact Decimal
costs/market rules and a predeclared fixed exit and valuation horizon. Variant
comparison holds all scenario settings except policy equal. The policy variant
actually drives the hypothetical decision. Original outcomes and reasons remain
visible and unchanged. Dynamic/passive/shared-capital or other unsupported shapes
produce typed unavailable results rather than silent substitution.

Hypothetical standalone P/L is not realized account P/L, causal alpha or a count of
economic opportunities. There is no time-bucket merging or automatic classification
of all NO_ACTION decisions as entry candidates. Exact duplicate candidate identities
are rejected; unsupported overlapping windows are disclosed.

## Native client and acceptance

The native paper service has a dedicated `reviewEvents` wrapper for existing
`paper_session_query.review_events`, preserving cutoff/cursor/configuration and
exact money strings. Its wire regression uses URLProtocol fixtures; that alone does
not establish installed-app or authenticated remote-consumer acceptance.

Current validation receipts and the requirement matrix belong to
`.omx/evidence/v3-remaining-implementation-20261020/`. Only executed checks are
verified. Historical provider first-seen facts, missing old trace/seed and absent
original automation decision records cannot be manufactured by this extension.
