# Data dictionary

This dictionary describes the public research concepts and serialized contracts used
by `sky-backcraft`. Rust types and checked constructors remain executable authority.
Unknown fields are rejected where the DTO declares a closed input contract.

## Scope vocabulary

| Term | Meaning |
| --- | --- |
| Venue | `UPBIT` only |
| Market | Any listed Upbit `KRW-<SYMBOL>` market; symbol existence is validated against the live market catalog at collection admission (1..=15 uppercase letters/digits) |
| Position model | Long/cash only; no short, leverage or borrowing |
| Exchange data | Public quotation candles only |
| Execution origin | `SIMULATED_ONLY`; no observed exchange fill |
| Evidence | Explicit operator-supplied public, non-sensitive contextual material |

### HTTPS runtime terms

| Term | Meaning |
| --- | --- |
| Crypto provider | Process-wide Rustls Ring provider installed once before HTTP clients |
| Platform verifier | Native trust integration used by the RMCP Reqwest HTTPS client |
| `reqwest-tls-no-provider` | RMCP feature that enables Rustls TLS while leaving provider installation to the application |
| TLS trust evidence | Platform-specific; current runtime evidence is macOS only |

The lock includes trust dependencies for multiple platforms, but their presence is not
runtime proof. On macOS the path uses upstream Security Framework/Core Foundation
wrappers. Project source owns no unsafe TLS/FFI code and includes no AWS-LC provider.

## Identity and hashes

IDs are typed namespaces even when their wire representation is a string. Do not copy
an ID into another namespace or infer identity from display text.

| Type | Identifies |
| --- | --- |
| `RequestId` | Caller-owned idempotency identity for a collection, plan or job request |
| `RawObjectId` | One immutable content-addressed raw response object |
| `ObservationId` | One normalized candle observation |
| `DatasetId` | One immutable dataset snapshot, including its semantic/provenance contract |
| `EvidenceId` | Logical Evidence item across revisions |
| `EvidenceRevisionId` | One immutable Evidence revision |
| `EvidenceSnapshotId` | One frozen set of Evidence versions |
| `RuleSnapshotId` | One explicit market-rule scenario or historically verified rule set |
| `PolicyId` | One stable editable policy lineage |
| `PolicyRevisionId` | One immutable definition revision within a policy lineage |
| `PolicyRevisionRef` | Exact policy/revision/definition-digest identity used by plans and runs |
| `PlanId` | One resolved experiment plan with frozen input/config digests |
| `JobId` | One durable job across attempts |
| `AttemptId` | One immutable execution attempt for a job |
| `RunId` | One backtest run and its fact ledger |
| `ModelId` | One independent market/strategy account within a run |
| `SignalId`, `OrderId`, `FillId`, `EpisodeId` | Linked fact identities inside a model ledger |
| `ArtifactId` | One catalogued export/report artifact |
| `ContentHash` | Lowercase SHA-256 content or canonical-serialization digest |

A job submission is idempotent only when the same `RequestId` names the same normalized
payload digest. Retry creates a new `AttemptId`; it does not overwrite an attempt.

## Time and intervals

| Type/term | Contract |
| --- | --- |
| `UtcTimestamp` | RFC 3339 instant normalized to UTC |
| `UtcRange` | Nonempty half-open interval `[start, end)` |
| `CandleInterval` | `m1`, `m5`, `h1`, `h4`, `d1` |
| Candle open/close | `[open_time_utc, close_time_utc)` |
| `fetched_at` | Conservative request-start observation cutoff |
| Decision interval | Completed-bar frequency at which a strategy may decide |
| Execution resolution | Bar frequency used to simulate fills; must divide the decision interval |
| Evidence availability | Explicit declared/observed time used by point-in-time eligibility |

Range boundaries must align to the selected UTC candle grid with zero fractional
seconds. KST display fields and Upbit's last-tick `timestamp` are not candle-open time.

## Exact numeric types

Economic values are checked Decimal newtypes and serialize as decimal strings.
Unrepresentable precision, overflow and invalid ranges fail instead of rounding silently.

| Type | Unit/invariant |
| --- | --- |
| `PriceKrw` | Strictly positive KRW price |
| `QuoteAmount` | Non-negative KRW amount |
| `AssetQuantity` | Non-negative base-asset quantity |
| `SignedAmount` | Signed exact amount used for PnL/fact reconstruction |
| `Weight` | Portfolio weight in `[0,1]` |
| `BasisPoints` | Explicit basis-point assumption/cost |
| `ProbeCount` | Completed candle count `1..=199` |

Floating point is limited to statistical inputs/results such as volatility, RSI and
annualized metrics. Non-finite values are rejected or represented by a typed metric
null reason; they never enter cash, quantity, fee or basis accounting. JSON enables
both `arbitrary_precision` for number literals and `float_roundtrip` for finite metric
floats.

## Market data and raw evidence

### `CandleRecord`

Normalized candle fields:

- market and interval;
- UTC open and close times;
- exact open, high, low, close and base volume;
- `completed`, true only when close is at or before the observation cutoff.

Completed sequences must be aligned, distinct, ordered and contiguous. Upbit can omit
intervals with no trades; the application reports a data gap rather than fabricating a
zero-volume candle.

### `RawObjectRef`

Catalog metadata for a raw gzip object:

- typed object ID and relative path;
- source URL, fetch and persistence timestamps;
- HTTP status and `Remaining-Req` header;
- raw and compressed SHA-256 hashes and byte counts;
- origin (`exchange_observed` or `synthetic_test_only`).

The raw body is published before its SQLite reference. Catalog reads verify the stored
object against its identity and hashes.

## Collection and datasets

### `CollectRequest`

| Field | Meaning |
| --- | --- |
| `request_id` | Durable idempotency key |
| `markets` | One to twenty distinct supported Upbit `KRW-*` markets |
| `range` | Evaluation `[start,end)` range |
| `data_resolution` | Source candle interval |
| `warmup_bars` | Extra data-resolution bars before `range.start` |
| `completed_only` | Must be `true` |

The evaluation range is limited to 366 days (31,622,400 seconds) and total grid size
to 30,000 rows. Duration admission compares exact seconds; the ceiling-day projection
is descriptive and does not inflate the reported excess. Collection makes at most 256
upstream calls and has a 1,800-second deadline.

Collection is incremental: stored completed observations from earlier collections
that overlap the requested coverage (same market and resolution) are reused, and only
the remaining missing grid segments are fetched. Warmup can be extended backwards and
the newest completed range appended without refetching the evaluation window. The
result is a new immutable snapshot; reuse counts appear in the manifest `reuse`
summary and remaining gaps or conflicts stay recorded as quality issues — gaps are
never filled.

### `CandleObservation`

One normalized candle plus:

- an observation ID and content digest;
- every source raw object ID;
- constituent observation IDs for derived/resampled rows.

Resampling preserves constituents; it does not invent provenance.

A derived dataset also records the source `DatasetId`, derivation version, target
interval and resulting immutable snapshot. Operator-supported targets are `h1`, `h4`
and `d1`; derivation reads stored observations and does not fetch replacement data.

### Dataset states

| State | Meaning |
| --- | --- |
| `READY` | Full required grid and quality contract admitted |
| `BLOCKED_DATA` | Snapshot persisted, but error-severity quality findings block research use |

`DatasetManifest` freezes the request, coverage, state, row count, normalizer version,
gap policy, semantic digest, provenance digest, origin, raw objects and quality issues.

Quality kinds include source gaps, duplicate conflicts, invalid OHLC, incomplete candle,
insufficient warmup, unavailable/corrupt source, identical duplicate and zero volume.
Severity is `INFO`, `WARNING` or `ERROR`.

Dataset query adds read-only `cause`, `cause_basis`, and bounded `evidence`
projections. `CONFIRMED_TRADING_INTERRUPTION` requires evidenced actual interruption
start and resume bounds covering the gap. A completed maintenance notice with an
unconfirmed actual start remains `UNKNOWN`, with
`OFFICIAL_COMPLETED_MAINTENANCE_MATCH`; partial overlap is labelled separately.
`SOURCE_CORRUPT` maps to `COLLECTION_FAILURE` with `SOURCE_CORRUPTION` basis.
Evidence includes the source URL, announced start, nullable `confirmed_start`, confirmed resume and
`exact_start_unconfirmed`. Classification never mutates stored issues, severity,
hashes or `BLOCKED_DATA`. See [maintenance evidence](upbit-maintenance.md).

## Experiments and plans

### Strategy families

| Kind | Contract role |
| --- | --- |
| `S1` | State/band family with explicit EMA, volatility lookback and coefficient |
| `S2` | Donchian-style entry/exit lengths |
| `S3` | Trend + RSI thresholds, holding limit and signal expiry |
| `S4` | S1 state plus annual volatility target, floor and rebalance band |
| `S5` | S1 state modified only by eligible Evidence |
| `BUY_AND_HOLD` | Explicit comparison model |
| `S1_COVERAGE_CONTROL` | Matched comparison for S5 Evidence availability |
| `OTHER` | User-authored finite `RULES` policy; never arbitrary executable code |

The family label is metadata for grouping, admission and reporting. Execution uses an
exact frozen definition, never a mutable family head. No policy is auto-tuned.

### Policy registry and revisions

Every data root seeds editable built-in policy lineages for S1-S5, Buy-and-Hold and
the S1 coverage control exactly once (first open). `PolicyOrigin` is `BUILTIN` or
`USER`. A `PolicyHeader`
contains the stable policy ID, family, origin, creation time, current head reference,
display name and revision count. Changing a display name or definition appends a new
revision; it does not mutate prior rows. A hard-deleted built-in policy is never
silently re-created on restart; explicit reinstallation goes through
`backcraft reseed-policies --data-root <root>`.

`PolicyRevisionRef` contains all execution identity fields:

- `policy_id`: stable lineage;
- `revision_id`: immutable occurrence in that lineage;
- `definition_digest`: canonical digest of the complete definition body.

`PolicyRevision` adds revision number, parent revision ID, frozen family/origin/body,
idempotent write request ID and creation time. Revision writes use
`expected_parent_revision_id` compare-and-set. A stale head is `CONFLICT`. Family and
origin are separate immutable lineage metadata; they are not part of the definition
digest and do not select code.

### Finite rules program

`PolicyProgram` is either a typed built-in strategy definition or a bounded `RULES`
program. The rules program contains:

- up to 16 named indicators: OHLC, volume, quote turnover, SMA, EMA, RSI, sample or
  annualized volatility, prior high/low, ATR, Bollinger Bands (`BOLLINGER_UPPER`,
  `BOLLINGER_LOWER`, `BOLLINGER_BANDWIDTH`, `BOLLINGER_PERCENT_B`), MACD (`MACD_LINE`,
  `MACD_SIGNAL`, `MACD_HISTOGRAM`), rolling Z-Score (`Z_SCORE`), rate of change (`ROC`),
  and rolling drawdown from peak (`DRAWDOWN_FROM_HIGH`);
- up to eight finite state slots with explicit initial and next-value expressions;
- up to 16 ordered rules; the first true condition supplies the target;
- a required fallback target and explicit signal-expiry policy.

Numeric expressions are finite constants, indicator/state references, actual weight,
held bars, position-aware unrealized return (`UNREALIZED_RETURN_BPS`) and episode trailing
drawdown (`TRAILING_DRAWDOWN_BPS`), Evidence multiplier/coverage, bounded arithmetic,
min/max/abs/clamp or a typed conditional. Boolean expressions are comparisons, and/or/not,
crossing tests or position-state checks. Targets are `HOLD` or a weight expression; the
resulting weight must still satisfy `[0,1]`.

The language has no loops, user functions, dynamic loading, filesystem/network access,
SQL, shell or arbitrary code evaluation. Definitions are limited to 64 KiB, 128 AST
nodes, depth 12, 16 indicators, 16 rules, eight states, 5,000 bars per individual
window and 20,000 aggregate window slots. Local IDs are unique 1..=64 character ASCII
alphanumeric, hyphen or underscore names. Evaluation records the matched rule, state
before/after, named indicator values and eligible Evidence trace in the signal ledger.

### `ExperimentSpec`

Every material assumption is explicit:

- schema version, dataset IDs, markets, evaluation range and strategies;
- for schema `2.0`, ordered exact `policy_selections` and an empty legacy `strategies` list;
- decision and execution intervals, latency and independent initial cash;
- buy/sell/maker fees and spread/slippage/impact assumptions;
- execution policy (`NEXT_BAR_OPEN` or bounded `PASSIVE_BUY`);
- market-rule snapshot, terminal policy and report clock;
- optional Evidence snapshot, PIT policy and unavailable-Evidence policy;
- deterministic seed.

The maximum is 20 datasets, 20 markets, seven strategy kinds and 84 models.
Market-rule and cost inputs require bounded labels/provenance; an explicit scenario is
not historical verification.

Schema `1.0` uses legacy inline `strategies` and no policy selections. Schema `2.0`
uses one to seven distinct exact policy revision references and no legacy strategy
bodies. The two selection modes cannot be mixed.

### `ResolvedPlan`

A frozen plan contains:

- `PlanId`;
- the validated `ExperimentSpec`;
- config and input digests;
- dataset and optional Evidence digests;
- per-model admission status/reasons;
- each admission's exact optional policy reference;
- complete ordered `policy_revisions` bodies for schema `2.0`;
- warnings and estimated fact count.

Model admission is `ELIGIBLE`, `BLOCKED_EVIDENCE` or `BLOCKED_DATA`. Planning does not
change the supplied request to make it pass. The configuration digest includes the
ordered frozen definitions. Retry and replay resolve from the embedded bodies and do
not read a newer registry head.

## Evidence and point-in-time policy

### Evidence purpose

| Value | Meaning |
| --- | --- |
| `POSTHOC_CONTEXT` | Review context only; never changes a strategy decision |
| `STRATEGY_INPUT` | May affect S5 only when point-in-time eligible |

### Evidence provenance

| Variant | Meaning |
| --- | --- |
| `FORWARD_CAPTURED` | Body and capture time/hash were preserved prospectively |
| `ARCHIVED_PUBLICATION` | Archive reference/time and preserved body hash are supplied |
| `DECLARED_LATEST` | Current declaration only; not historical PIT proof |

`STRICT_PIT` accepts only Evidence available under the strict clock contract.
`LATEST_VERSION_PROXY` is an explicit proxy policy and remains distinguishable in facts.
The application does not fetch or interpret Evidence. Bodies, hashes, source references,
scope, availability, validity and revision lineage are operator inputs and validated.

## Durable jobs and attempts

### Job payloads

| Kind | Output |
| --- | --- |
| `COLLECT` | Dataset ID |
| `BACKTEST` | Run ID plus completed/blocked model counts |
| `EXPORT` | Artifact IDs |
| `VERIFY` | Validation report |

### Job/attempt status

| Status | Meaning |
| --- | --- |
| `QUEUED` | Durable attempt awaits the single compute owner |
| `RUNNING` | Claimed by the current process |
| `COMPLETED` | Terminal successful output |
| `PARTIAL` | Terminal bounded output with warnings |
| `FAILED` | Terminal typed failure |
| `CANCELLED` | Terminal cancellation acknowledged by the owner |
| `INTERRUPTED` | A prior process ended while the attempt was running |
| `BLOCKED` | Terminal research block such as missing data/Evidence, optionally with output |

Progress always records a bounded stage. `committed_records`, `count_unit` and
`last_committed_event_seq` are nullable: absence means the current stage has no
truthful committed count or event sequence. A present count is explicitly tagged as
`DATASET_ROWS`, `LEDGER_FACTS`, `ARTIFACTS` or `CHECKED_MODELS`. Cancellation request
and cancellation completion are different states.
The durable queue limit is eight, compute concurrency is one and attempt history is
bounded to 32. The runner exposes admission/availability, active job identity and
queued/running counts. It polls SQLite every second in addition to in-memory wakeups,
so durable work is not dependent on a lossless notification.

Successful dataset, finalized run, artifact/validation and terminal attempt output are
published atomically in one SQLite transaction. The terminal state is not committed
before its referenced result.

### Immutable history pages

`HistoryQuery` pages global runs or jobs newest-first. Cursors combine creation time
with the typed run/job ID, so equal timestamps remain stable. `PolicyQuery` separately
lists policy heads, reads one exact revision, pages a lineage's revisions newest-first,
or pages runs filtered by one complete `PolicyRevisionRef`. Limits are `1..=100`.

`RunHistoryEntry` records run/job/attempt/plan identity, created time, terminal status,
input and optional semantic digest, completed/blocked/failed/model counts and every
frozen policy reference. `JobHistoryEntry` records job/request identity, job kind,
current status, attempt count and current attempt ID. History is an immutable audit
projection, not a command surface and not permission to reuse stale mutable inputs.

## Ledger facts

Each model has an independent account and append-only linked facts.

| Fact | Meaning |
| --- | --- |
| `SignalRecord` | Decision outcome, exact policy reference/trace, indicator snapshot and causal context |
| `OrderRecord` | Simulated order intent, requested quantity/price and status |
| Order event | State transition for one order |
| `FillRecord` | Simulated execution, fee, quantity, price and timing |
| `EpisodeRecord` | Position episode with realized/unrealized path, fees, MAE/MFE and holding time |
| `AccountMark` | Exact cash, quantity, basis and equity at a defined mark point |
| `ModelLedger` | One model's signals, orders, events, fills, episodes and marks |
| `RunBundle` | Frozen inputs plus every model ledger and artifact dependency |

Signals occur after completed decision bars. Fills follow the explicit execution policy,
latency, market-rule and participation constraints. Fees apply on the configured sides.
Terminal mark-to-market and scenario liquidation are distinct facts.

`FillRecord.price_cost_attribution` is an immutable legacy-compatible signed price
delta with unit `KRW_PER_BASE_UNIT`; it is already embedded in the simulated fill
price. Review/cost projections multiply it by fill quantity and expose the aggregate as
`embedded_price_cost_quote` or `embedded_price_cost_attribution` with unit `KRW`.
Neither value is an additional cash debit, and fees remain separate.

`EpisodeRecord.exit_reason` is the historical execution result field. Review
`exit_details.execution_result` repeats the verified closing execution outcome,
`closing_signal_id` identifies the exact linked closing signal, and
`strategy_exit_reasons` preserves that signal's strategy reasons. Open episodes have
empty exit details; readers do not infer strategy intent from an execution result.

For policy-driven models, `ModelLedger.strategy` is the frozen `StrategyBinding`, not
only a family enum. Each signal preserves `policy_ref`, matched rule/fallback reason,
state transition, named indicator values and optional Evidence eligibility trace.

## Reporting, export and verification

Review output includes every model plus metric definitions, equity/cost/episode
summaries, daily slices, drawdown periods, regime projections and bounded selected
signals. Per-model result summaries expose `initial_cash`, `terminal_equity`,
`total_return_ratio`, `total_fees`, `fill_count`, `episode_count`,
`closed_positions`, `open_positions` and `embedded_price_cost_quote`. A non-completed
model keeps the nullable financial fields null and supplies `financial_null_reason`;
undefined review statistics use a typed null reason rather than NaN, infinity or zero
substitution.

| File | Meaning |
| --- | --- |
| `manifest.json` | Package identity, scope, artifact/dependency hashes and replay qualification |
| `review.json` | Typed fact-only research review |
| `ledger.json.gz` | Bounded portable `RunBundle` facts and frozen dependencies |

New packages use directory suffix `-export-v5`, manifest schema
`backcraft-export-v5`, and review schema `spot-lab-review-v2`; V3 and V4 packages
(`spot-lab-export-v4` and earlier) still verify. V4 and V5 keep portable
basename paths, but each manifest `ArtifactRef.id` is already the exact public
catalog/retrieval ID. Job publication qualifies storage paths without changing IDs;
all files and the terminal job state are catalogued in one transaction. IDs include
the run, export scope/version namespace and file hash, so another export's matching
filename is never used as a substitute.

V4 declares raw fill price-cost unit `KRW_PER_BASE_UNIT` and review unit `KRW`.
Readers retain v1-v3 byte/hash compatibility. Historical v1-v3 manifests contain
package-local IDs that may fail public retrieval; these files are not rewritten or
silently aliased. Create a new export for corrected v4 references. The receiver can
still receive old bytes via explicit job metadata, but reports
`manifest_references_followed=false` and a legacy warning.

The compressed ledger limit is 128 MiB and decoded limit 512 MiB. Readers reject unknown
files, path traversal, hash mismatch, malformed/multi-member gzip, trailing bytes and
incompatible provenance.

### Artifact retrieval

The MCP `artifact_query` input is tagged by `action`:

| Action | Fields | Result |
| --- | --- | --- |
| `list` | `run_id` | Catalogued immutable descriptors for the run |
| `read` | `artifact_id`, `expected_sha256`, `offset`, `limit` | One hash-pinned `HEX` chunk, maximum 128 KiB |

An artifact descriptor includes file/media metadata, stored byte count/hash, optional
decoded gzip identity, completion state, and exact retrieval tool/read arguments.
Completed or partial export-job reads attach matching descriptors plus a list query.
Clients verify each chunk and the final whole-file byte count/SHA-256; the descriptor
does not grant access to a server path.

`verify-export` checks fact links, identities and exact accounting independently of the
engine. `replay-export` additionally requires a replay-qualified package and performs a
separate replay comparison. Either can return a non-PASS validation report.

Backup manifests cover the SQLite snapshot, raw objects, datasets and artifacts.
Restore targets a new exclusively locked root, verifies every copied hash/digest and
independently verifies every finalized restored run bundle before success.

### Result query actions

The MCP `result_query` input is tagged by `action`:

| Action | Fields | Result |
| --- | --- | --- |
| `ledger` | `query` (`run_id`, optional model, section, range, cursor, limit) | One bounded typed ledger page |
| `summary` | `run_id` | Run identity/state plus bounded model result summaries |
| `costs` | `run_id`, `model_id` | Exact fee/gross/net/embedded-cost summary for one model |

### Hard deletion

Deletion is a shared two-step contract (`resource_delete_preview` then
`resource_hard_delete`), available to every caller of the instance with the same
safety conditions; there is no owner-only restriction. Inputs are registered
resource IDs only (`policy`, `dataset`, `job`, `run`, `evidence_snapshot`,
`artifact`); no SQL, paths or shell fragments are accepted. Execution removes the
business rows in one transaction and then deletes the scope's exclusive files
(exclusive raw objects and export artifacts); shared observations and raw objects
referenced by surviving resources are retained and disclosed in the preview. Live
references refuse without explicit `cascade`; queued or running jobs refuse
unconditionally. Execution confirms by echoing the exact preview: the server
revalidates the scope, the binding token and the 600-second expiry, so an expired
or changed scope is refused.
A minimal `deletion_journal` row drives file-removal recovery after interruption; it
records paths and sizes only, never deleted business content. Deleted built-in
policies are not re-created on restart; reinstallation is explicit
(`backcraft reseed-policies`). Hard deletion frees database pages for immediate
reuse and runs `VACUUM` so the 256 MiB database cap and data-root capacity checks
recover; storage-media or external-backup erasure is not claimed.

## Validation statuses and error classes

Validation status is `PASS`, `FAIL`, `NOT_RUN` or `NOT_APPLICABLE`. A status is evidence
only for the verifier and inputs that actually produced it.

Common error classes:

| Error | Meaning |
| --- | --- |
| `INVALID_CONFIG` | Request shape or explicit value is invalid |
| `INSUFFICIENT_WARMUP` | Required historical bars are unavailable |
| `DATA_GAP` | Required candle/grid continuity is missing |
| `INPUT_HASH_MISMATCH` | Frozen or supplied content differs from its digest |
| `BLOCKED_EVIDENCE` | Required eligible Evidence is absent |
| `NETWORK_UNAVAILABLE` | Public Upbit dependency failed |
| `RATE_LIMITED` / `TEMPORARILY_BLOCKED` | Upstream quota or ban response |
| `CAPACITY_EXCEEDED` / `RESOURCE_LIMIT` | Bounded admission or size ceiling reached; request limits include a structured report |
| `CONFLICT` | Immutable/idempotent state conflicts with the request |
| `DATA_CORRUPT` | Stored/exported data failed integrity checks |
| `CANCELLED` | Cooperative cancellation was acknowledged |
| `UNVERIFIED_MARKET_RULES` | Supplied rule provenance does not cover the range |
| `ACCOUNTING_INVARIANT_FAILURE` | Exact fact/accounting reconstruction failed |
| `OUTCOME_UNKNOWN` | Work was admitted but reply was lost; durable read-back is required |
| `CONTRACT_PARSE` | External or serialized data violates its typed contract |
| `INTERNAL` | Application plumbing failed; public MCP responses sanitize details |

The structured request-limit report contains `request_size`, `active_limits` and one
`exceeded` item. The exceeded item provides a unit-bearing name, requested, allowed,
exact excess and actionable reduction conditions. Collection duration uses
`COLLECTION_EVALUATION_SECONDS`; both request and active-limit DTOs also expose the
366-day ceiling as a convenience field.

## Verification boundary

## Storage accounting and hard deletion

`lab_status.storage` separates SQLite catalog health from file areas:
`sqlite.allocated/live/reusable/wal/limit_bytes` (`allocated = page_count ×
page_size`, `reusable = freelist_count × page_size`), plus `raw_bytes`,
`sealed_ledger_bytes`, `exports_bytes` and `total_managed_bytes`. The SQLite
limit is a catalog safety cap (512 MiB), not the total storage footprint.

Completed runs are sealed into content-addressed gzip chunks under `ledgers/`
(`runs.ledger_state`: DETAIL → SEALED → COMPACTED; catalog in
`run_ledger_chunks`, format `ndjson-gzip-v1`). A COMPACTED run keeps its full
review capability through the sealed-chunk fallback; detail rows live only in
the chunk files.

Hard deletion is a shared two-step contract: `resource_delete_preview(kind, id)`
returns blockers, cascade groups, retained shared resources, reclaimable file
bytes and an expiring confirmation token; `resource_hard_delete(preview,
cascade)` removes the business rows and the scope's exclusive files for real.
Run deletion cascades to the producing job/attempt history; dataset deletion
cascades to derived datasets, plans, runs and jobs; datasets and policies are
never deleted backwards from a run. Queued/running jobs refuse deletion. The
response reports `deleted_db_rows/files/file_bytes` and compacts the catalog
(freed pages return to the freelist for reuse). Built-in policies are not
re-created after deletion; reinstallation is explicit (`backcraft
reseed-policies`). Public job failures pass `RESOURCE_LIMIT` and
`INVALID_CONFIG` messages through bounded so callers see the actionable reason.

The dictionary defines names and invariants. It does not prove the current source has
completed CI, runtime, public transport or E2E gates. The current state is
`IMPLEMENTED_UNVERIFIED`; historical probe-baseline evidence is scoped separately.

No current-fingerprint PASS is asserted here. Latest full CI, matching-fingerprint
financial acceptance and whole-goal E2E require separate receipts.
