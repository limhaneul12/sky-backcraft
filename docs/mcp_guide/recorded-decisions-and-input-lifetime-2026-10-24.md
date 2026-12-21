# Recorded decisions and active job inputs

This change has two independent contracts. It preserves the existing SQLite owner,
policy evaluation order, economic decisions, session histories and trading controls.
Validation receipts are recorded separately; source changes do not establish
installed-app or authenticated consumer acceptance.

## Recorded buy and no-buy reasons

New engine decisions retain the actual portfolio weight and the condition evidence
used on the original evaluation pass. Rules traces and built-in strategy guards
record visited comparisons, operands, thresholds, crossings and weight bands.
Skipped guards remain NOT_EVALUATED; unavailable crossing history remains UNKNOWN.
No extra policy evaluation or LLM reconstruction supplies the explanation.

`paper_review_query` with `action=decision` exposes `recorded_decision` for the
selected event/signal at its inclusive saved cutoff. The existing automation
decision detail exposes the same explanation vocabulary. Strategy direction,
constrained direction and order/fill outcome remain separate. Linked later order
updates and fills are included only through the selected cutoff. Reads neither
poll a feed nor advance sessions or admit orders.

Native paper and automation review views show the saved explanation and fixed
Korean labels. Paper review uses the passive saved-event endpoint and keeps the
selected cutoff until the user refreshes the snapshot.

A candidate blocked before evaluation may append a DECISION_DEFERRED preparation
fact. The observation identity, decision time, readiness status and actual bar
counts are retained. Repeated unchanged preparation is deduplicated; a changed
readiness state is retained. Preparation alone creates no signal, order, intent,
processed candle or evaluator/capital progress. Its event/header sequence may
advance without changing the original checkpoint body or economic cursor.

After evaluation, private-account recovery can defer admission or a reserved
order's send claim. An effect-authorization failure after a send claim also records
its observed gate result. These deduplicated facts link the original intent,
observation and optional order identifier without changing the evaluation, pending
intent, order/reservation state or cursor. They describe historical deferral and
do not imply HOLD, rejection, cancellation or a known exchange outcome.

Historical v1/v2 backtests retain their pinned model-ledger JSON, including omission
of the newly added diagnostic fields. V3 backtests, paper and automation retain
new captures. Old optional fields remain omitted on reserialization. Missing old operands,
position context or traces remain NOT_CAPTURED. Historical records are not
backfilled. Artificial terminal exits do not present a copied earlier trace as a
new strategy judgment. This is a saved-fact explanation, not a claim that a
strategy was profitable or that every NO_ACTION was a missed entry.

## Input lifetime

New submission and retry derive the transitive typed input closure and verify its
stored identities and required files in the same Store transaction that admits
the attempt. Direct jobs, research-suite children and scheduled children share
that boundary. Identical submission readback remains idempotent even after a
terminal job's inputs were deliberately deleted; a new retry still requires
valid inputs. A queued candidate whose inputs disappear after admission records
an explicit failed attempt; later healthy queued work remains claimable. Valid
BlockedData datasets remain admissible for their existing blocked-result behavior.

Queued and Running attempts protect input datasets, plans, raw/evidence/policy
resources and linked run/export resources against direct, cascade and batch
deletes. Execution rechecks the closure even if a deletion preview predates the
consumer. A running cancel request keeps protection.

Claim installs a Store-owned hold keyed by attempt. It covers the job and output
identities as well as its inputs, and survives terminal publication until the
worker finishes readback, sealing and its final storage use. A prior attempt's
release cannot release a later attempt's hold. The existing worker/restart
lifecycle owns recovery; there is no second database writer, timer or expiring
lease. Once actual use ends, deliberate terminal-resource deletion remains
possible under the existing deletion contract.

## Compatibility and operating boundary

New optional fields preserve old absent-field JSON shapes and old identities.
Forward migration 26 extends the automation event-kind CHECK and copies existing
event JSON without rewriting its bytes; migrations 1–25 retain their checksums.
The new event kind is a roll-forward data-contract extension: an old strict reader
may reject it. Deploy compatible Rust and native readers together. No migration
rewrites old events, policies, ledgers or checkpoints.

The implementation and isolated tests do not authorize operating-app replacement,
restart, OAuth changes, gate changes, real orders or strategy start/resume. Those
proof and effect boundaries remain separate from source, native compile and
fixture/runtime validation.
