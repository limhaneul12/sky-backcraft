# Read-only JSON review (v3 request)

The original 2026-10-18 delivery below is historical. The user authorized the
remaining observation/audit/counterfactual implementation on 2026-10-20;
see [the additive contract](json-review-extensions-2026-10-20.md). Source, test,
installed-runtime and consumer acceptance for that extension are tracked separately.

## Accepted scope and cleanup plan

Reuse saved decisions, immutable policy revisions, accounting verifiers and research
exports. Do not add an evaluator, AI service, ledger, trading rule or persistent
counterfactual engine. Preserve existing dirty work and all operational state.

Discovery found two concrete paper review gaps: legacy `list/get/events` can poll
and reconcile, and event pagination has no fixed upper sequence. Add one explicit
`review_events` action using the existing DatabaseOwner and append-only event
table. Keep legacy requests/responses unchanged. Reuse the event-page loader for
bounded and legacy reads; avoid duplicating event decoding or policy ASTs.

Before implementation, add a regression for query-only reads, fixed-cutoff paging
across an append, unchanged original events, exact policy identity and old JSON
compatibility. Then run focused checks and canonical `cargo xtask ci`. No speed
claim is planned; retain bounded rows/bytes and inspect the indexed SQL range.

Claude Sonnet 5.5 reviewed this boundary and recommended an additive read route,
an explicit cutoff and a single read transaction. Argon architecture review was
completed using the shared bridge with actual model `gemini-4-argon-high` (75.08s).
Claude used `claude-sonnet-5-5-medium` (50.94s). These are advisory design reviews,
not executed correctness evidence. Local receipts: `.omx/evidence/json-review-2026-10-18/`.

## Reuse matrix

Source paths below are relative to `crates/lab/src/` unless otherwise stated.

| Requirement | Classification | Existing owner / exact reuse and limits |
| --- | --- | --- |
| Saved paper decisions, state, targets, reasons, linked orders/fills | ALREADY_SUPPORTED | `contracts/ledger.rs::SignalRecord`, `contracts/paper.rs::PaperSessionEvent`, `storage/paper_store.rs::paper_list_events`. Preserve each event, including `NO_ACTION` and `POLICY_FALLBACK`. |
| Query without driving processing, fixed cutoff | OBSERVABILITY_GAP → implemented | `PaperSessionQuery::ReviewEvents` → `jobs/research_control.rs` → `storage/paper_store/review.rs::paper_review_events`; SELECT-only transaction through the same DatabaseOwner. |
| Exact original settings and policy | ALREADY_SUPPORTED; exposure improved | Reuse `PaperSessionStartRequest`, `PaperMarketStart`, `PolicyRevisionRef`; return original execution/latency/costs/rules/initial capital. `policy_query.get` resolves exact ID/revision/digest, never current head. |
| Arbitrary supported market / existing policy | ALREADY_SUPPORTED | Identifiers come from session/events; no symbol allow-list in review. Existing market validation, three-market session bound and engine policy capabilities remain. Test uses synthetic `KRW-ADA`, BuyAndHold and another existing builtin. This does not admit a new listed market or asset class. |
| Nested conditions, state and order | ALREADY_SUPPORTED | `contracts/policy.rs::{BoolExpr,NumericExpr,RulesProgram,PolicyTrace}` and `policy_engine.rs::RulesEvaluator`: ordered rules, AND/OR/NOT, crosses, state and numeric expressions. Fetch original AST once. Do not flatten all conditions into AND or infer roles from names/timeframes. |
| Per-condition historical evaluated/short-circuit trace | UNVERIFIED / not captured by current trace | `PolicyTrace` records matched rule/state/evidence, not a per-condition execution tree. Missing detail cannot establish FALSE or NOT_EVALUATED. Read original JSON anyway; no new evaluator. |
| Input values, units and source | ALREADY_SUPPORTED with limits | `IndicatorSnapshot.policy_values` + original AST declare inputs; exact economic values remain Decimal strings, indicator/state values remain finite f64. `SignalRecord.source_bar_ids` records the decision bar, not a closure of all MTF indicator inputs. |
| Independent snapshot-rule / source-indicator audit | IMPLEMENTATION_GAP, deferred by requested scope | No independent generic evaluator is added. Return raw AST/saved facts; interpretation must label these lanes NOT_PROVIDED/INSUFFICIENT_EVIDENCE. Recalling the operational evaluator would not prove independence. |
| Saved accounting/event/reference checks | ALREADY_SUPPORTED | `paper/verification.rs::verify_paper_session`; pure `paper_session_query.request` → `paper_readback_request` exposes current scoped PASS/FAIL/NOT_AVAILABLE and lifecycle without polling/reconciliation. Match session sequence to review cutoff before associating it. It is not strategy/source-indicator/provider-time/benchmark/profitability certification. |
| MOCK/LIVE automation review | ALREADY_SUPPORTED | `automation_session_query` decisions/detail/performance/export_manifest/export_read, `storage/live/automation_review.rs`, `reporting/automation_review/`. Private read authorization remains. Use saved evaluation, original MOCK/LIVE and explicit KRW fields. Offset decision pages are individual read snapshots; digest-pinned export is required for consistent whole-session review. |
| BACKTEST / shared capital / regime | ALREADY_SUPPORTED | `result_query` summary + model-scoped ledger; portfolio contributions and regime summary; `research_suite` comparisons. Bind the exact `run_id/model_id/policy_ref`, not the first implicit model. Export preserves frozen plan/datasets; `verify_run` and same-engine replay have different proof scopes. |
| Candidate research vs rejected-event counterfactual | ALREADY_SUPPORTED research; event attribution UNVERIFIED | Existing predeclared suite variants compare frozen policies/costs/folds. No event-linked missed-trade result was found. Existing runtime suite availability was not queried. No new suite, collection or comparison session is started. |
| Strategy contract mismatch / risk limits | ALREADY_SUPPORTED facts; approved requirement comparison NOT_PROVIDED | Read frozen program/execution/risk settings and existing admission/preflight. Target weight is a requested target, not automatically a continuously enforced cap. Paper models have independent capital; portfolio backtests have a shared pool. No natural-language approval contract is generated. |
| Repeated decisions vs opportunities | UNVERIFIED / NOT_DEFINED | Preserve all decisions. No policy-neutral candidate/deduplication contract was found; do not merge by H1/M5 time or publish an economic opportunity count. |
| Provider first-seen/real-time proof | UNVERIFIED where absent | Logical candle/evaluation clocks, processing clock and feed readiness are distinct. No fabricated provider receive/validation timestamps. No operational source query was made. |
| Existing historical session and events 1108–1110 | UNVERIFIED current runtime | Pasted values are preserved in a separate labeled example. Original DB/session/policy was not opened or modified. |

No operational configuration gap was repaired or inferred from an unavailable
runtime. Full source-rule/source-indicator evaluators would require a separate
design: **NO_NEW_ENGINE_NEEDED / NO_NEW_FEATURE_REQUIRED** for this request's B/C
extension. A was minimally improved; **NO_SERVER_CHANGE_REQUIRED does not apply**
because the original paper query had processing side effects and no cutoff.

## Common JSON retrieval contract

The existing tool `paper_session_query` adds only the `review_events` action:

```json
{"action":"review_events","session_id":"paper-session-example","cursor":null,"as_of_sequence":null,"limit":50}
```

The response is `PaperSessionReviewPage`, schema `1.0`:

- `configuration`: original request ID, exact policy reference, decision and
  execution intervals, latency, fill policy, per-market initial cash/cost/rules.
  This is the existing start-settings DTO, not a command to start a session.
- `mode`: original `SIMULATED`, not renamed LIVE/PAPER/BACKTEST. Automation and
  backtests retain their existing contracts and units.
- `as_of_sequence`: inclusive event-prefix cutoff, pinned on the first request.
  This is a sequence boundary, not a provider timestamp or a global DB snapshot.
- `cursor`: opaque continuation cursor returned in `page.next_cursor` (`null` initially).
- `page`: unchanged `PaperSessionEventPage`. `total_count` counts the complete
  prefix `[1, as_of_sequence]`, independent of the lower cursor; `returned_count`
  counts this page; `next_cursor` is the continuation token if more exist.

Echo the returned `next_cursor` (and optional matching cutoff) on continuation:

```json
{"action":"review_events","session_id":"paper-session-example","cursor":{"sequence":50,"as_of_sequence":120},"as_of_sequence":120,"limit":50}
```

Stop at `next_cursor: null`. This means no more rows in the **requested suffix**;
it is a whole-prefix review only if the consumer started at zero and collected
every page. New events above the cutoff are excluded even after a process restart.
There are no market/outcome filters: consumers retain all events in this prefix
before computing a filtered summary. Any consumer filter must disclose its own
denominator. Missing prefix rows and returned-event SQL/JSON sequence disagreements
fail closed. Unread rows are not validated by this page; it is not a whole-history audit.
Future cutoffs, lower cursor beyond cutoff, missing cutoff on continuation, unknown
sessions and invalid limits are rejected. Empty sessions/cutoff zero are valid.

Bounds are 1–100 rows and 128 KiB of raw event JSON per review page, with a single
extra row for cursor detection. Oversized pages return RESOURCE_LIMIT; lower the
limit. One oversized event remains unavailable rather than silently truncated.
The existing HTTP response ceiling still applies. No full-history materialization,
new index, persistent snapshot, cache, AST clone per decision or new DB owner is
introduced. The primary `(session_id, sequence)` key serves both bounds. No speed
or RSS improvement is claimed. The shared page loader avoids decoding the
lookahead event; legacy pages retain their old row/byte allowance and wire shape.

Resolve the returned `configuration.policy_ref` using the existing tool:

```json
{"action":"get","reference":{"policy_id":"policy-example","revision_id":"policy-revision-example","definition_digest":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}}
```

For lifecycle, freshness and existing independent accounting/event/reference
verification, reuse `paper_session_query` with the returned
`configuration.request_id`:

```json
{"action":"request","request_id":"review-fixture-0"}
```

This existing Request path also avoids polling/reconciliation. Require `found`,
the same `session_id` and exact `policy_ref`; compare `session.sequence` with
`as_of_sequence`. Its verification covers the **current session prefix**; if the
sequence differs, keep that status separate and mark historical-prefix verification
UNAVAILABLE. Freshness is a response-time projection and can change without a
durable write. The immutable receipt's sequence is the old command result, not
the current session sequence. Do not issue a write to obtain a missing receipt.

**Deployment boundary:** this is a source contract. The installed server/consumer
has not been replaced or restarted. An older server may reject the new action.
Legacy `list/get/events` can still poll/reconcile; use `review_events` for passive
paper review. Existing `policy_query.get`, result and automation review paths keep
their original authorization/resource limits. No GPT service is needed.
The mixed-action tool's MCP `read_only_hint` and `idempotent_hint` are conservatively
false because of those legacy effects; `review_events` and `request` themselves
remain query-only.

Read-only automation requests (use an existing authorized session):

```json
{"action":"decisions","session_id":"automation-session-example","offset":0,"limit":50}
```

```json
{"action":"decision","session_id":"automation-session-example","intent_id":"automation-intent-example"}
```

For export, call `export_manifest`, then `export_read` with its exact file,
`expected_sha256` and `expected_snapshot_digest`. If the session changes, a pinned
read fails instead of mixing versions; obtain a fresh manifest and discard old
chunks. Saved `recorded_at_utc` is not provider first-seen evidence.

Read-only existing backtest and research queries:

```json
{"action":"summary","run_id":"run-example"}
```

```json
{"action":"ledger","query":{"run_id":"run-example","model_id":"model-example","section":"signals","range":null,"cursor":null,"limit":100}}
```

```json
{"action":"comparisons","suite_id":"suite-example","offset":0,"limit":100}
```

The last request belongs to `research_suite`. Also reuse `result_query` actions
`portfolio_contributions` and `regime_summary` with the exact existing `run_id`.
These examples are request templates; illustrative IDs do not establish any live
session/run/suite. An absent result stays UNAVAILABLE, not zero return.

## Interpretation and provenance

Recorded facts, contemporaneous trace, saved-snapshot reconstruction and hypothetical
performance are separate evidence layers. This change exposes only recorded facts.
Never replace `POLICY_FALLBACK` with a later interpretation. With no per-condition
trace, the fact of evaluation is UNKNOWN/NOT_CAPTURED; NOT_EVALUATED is justified
only by actual trace evidence. A missing/warmup input is not FALSE. Original nested
AST operators and declared order remain authoritative; role is UNSPECIFIED unless
the policy explicitly declares it. NO_ACTION, absent intended side or target zero
alone do not establish a rejected order or a failed entry filter.

`engine.rs::push_signal` sets `signal_time` and `decision_available_at` from the
evaluation's logical decision time. `paper.rs::step_bar_with_prepared_sources`
can evaluate the previous decision bar during the next execution bar for
NEXT_BAR_OPEN simulation. `PaperSessionEvent.candle` identifies the enclosing bar;
`finalized_at` is its logical close. `source_event_at` is the processing `now_utc`
passed to the paper engine. None is automatically a provider first-observed time.
Therefore 10:00 logical signal versus 10:05 enclosing M5 close can reflect existing
next-bar simulation semantics; it proves neither reception at 10:00 nor a feasible
live fill then. The saved event/source inputs must be checked before interpreting
an individual historical case. A single M5 source reference cannot verify all H1/H4
indicator inputs, their seed/warmup or provider availability.

RUNNING describes lifecycle. Existing freshness is based on the age of the last
finalized decision candle; LIVE freshness alone does not establish real-time
receipt. Feed readiness, last evaluation, ledger freshness and provider observation
are separate. Normal upper-timeframe completed-bar age and REST confirmation wait
are not sufficient evidence of a fault.

Economic fields preserve their existing exact decimal strings and native unit
contracts. Current paper/automation economics are Upbit KRW spot; this work adds
no asset/position/currency support. Indicator/state values remain f64 calculations,
not upgraded precision by decimal formatting. `Weight` is a fraction, costs are
basis points, quantity uses the market base asset. Paper initial cash is independent
per market; do not add simultaneous independent returns as shared-capital profit.

`SNAPSHOT_RULE_AUDIT` and `SOURCE_INDICATOR_AUDIT` are NOT_PROVIDED by this route.
Accounting/event/reference PASS stays limited to its reported verifier scope.
Counterfactual variant assumptions, event candidates, filter roles and deduplication
are NOT_DEFINED/NOT_PROVIDED unless an existing frozen research result supplies
them. No missed-buy count, ex-post peak sale, alpha or causal performance claim is
produced. Existing v2/history examples remain historical and are not overwritten.

## Verification

Final checks ran on 2026-10-18 KST with the repository's Rust 1.98.0 toolchain and
`CARGO_TARGET_DIR=/Volumes/256.SSD/RustBuild/sky-backcraft`:

- `cargo xtask ci`: **PASS**, exit 0. Includes rules, formatter, workspace/all-target
  compiler and Clippy, then tests. 487 tests passed, zero failed, five explicitly
  ignored (three opt-in library fixture/provider lanes and two provider integration
  tests). Receipt: `.omx/evidence/json-review-2026-10-18/verified-ci.log`.
- `cargo test -p spot-lab paper_review --lib`: **PASS**, two focused tests before
  the byte/corruption test was added. The final canonical run includes all three
  new tests, including the subsequent session SQL/JSON-header corruption guard.
- `./scripts/shell/test-native-automation.sh`: **PASS**, exit 0; native automation/paper
  wire regressions, policy-delete protocol, application/fixture compilation and
  isolated live-order-control protocol checks. This is native fixture/compile
  evidence, not installed-app visual or live-provider acceptance.
- Python JSON parse/round-trip and supplied historical GT arithmetic: **PASS**.
  BTC is true/false; XRP and ETH are false/false for the supplied comparisons.
  This does not independently calculate indicators or validate the original policy.
- `git diff --check`: **PASS**. CodeGraph status/sync were run; the index reported
  up to date. Static call relationships are not runtime proof.

Final judgment: **MINIMAL_OBSERVABILITY_CHANGE; local source/tests PASS; operational
acceptance PARTIAL/UNVERIFIED**. No original session/DB/policy/ledger was queried or
changed; no order, collector, LIVE gate, restart, deployment, commit or push occurred.
The new action is not verified against an installed server or authenticated GPT
consumer. Ignored provider lanes, original events 1108–1110, source-indicator audit,
independent strategy audit and rejected-candidate performance remain outside the
executed evidence. These gaps do not authorize creating new operational data.

| Acceptance claim | Regression / existing proof surface |
| --- | --- |
| Other fixture market, two existing policies, original event values, frozen refs/config, decimal round-trip, stable cutoff across append, empty/cursor/error paths, duplicate header corruption | `paper::tests::paper_review_pins_pages_without_changing_saved_facts` |
| Query never drives a stopped producer / mutates a RUNNING isolated session | `jobs::tests::paper_review_query_does_not_drive_a_stopped_runtime` |
| Raw byte bound, SQL/JSON event identity, lookahead without decoding discarded event | `storage::paper_store::review::tests::event_page_bounds_bytes_and_checks_identity_without_decoding_lookahead` |
| Original state update order, cross history, causal MTF, guarded numeric conditions | Existing `policy_engine::rules::tests::{state_updates_read_one_prior_snapshot_and_commit_simultaneously,cross_history_advances_behind_an_earlier_matching_rule,numeric_if_guards_division_and_target_bounds_fail_closed,cross_interval_source_feed_is_causal_deterministic_and_leak_free}` |
| Same engine/order/fill calculations and restart/causal boundaries retained | Existing `paper::tests::paper_continuation_warmup_restart_equivalence_and_causal_guards`, paper lifecycle/recovery tests and reporting accounting fixtures; production policy/engine/accounting code was not changed by this task. |
| Exact policy lineage, source closure and bounded export | Existing `reporting::tests::{frozen_policy_lineage_is_exported_and_trace_corruption_is_rejected,verifier_requires_complete_ordered_source_and_derived_dataset_closure,export_is_deterministic_bounded_and_rejects_trailing_gzip_bytes}` |
| No fabricated zero for unavailable research candidates / shared-capital semantics | Existing research unavailable-candidate and portfolio shared-pool tests; no new research run created. |
| Old MCP annotations/requests and native paper event decoding | Existing MCP wire regression with corrected conservative hint; `scripts/shell/test-native-automation.sh` checks native wire fixtures and compilation. |
| Historical BTC/XRP/ETH arithmetic | Python JSON parse/round-trip and direct GT checks against the supplied values only. No live read, approved-policy comparison or source-indicator audit. |

Three regression tests were added. The existing decode/cursor assembly moved into
one shared bounded loader; its discarded lookahead deserialization and stale import
were removed. No unrelated dead/legacy deletion was justified. No dependency,
database migration, policy/evaluator/order calculation, service, collector or
counterfactual implementation was added.

Private Harness content is not embedded. Existing v2 documents/data remain untouched.
