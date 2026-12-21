# Operator guide

This guide describes the current local research interface. It is not a deployment
runbook and does not claim that the current source has passed its full
acceptance matrix.

## Safety boundary

- Public research uses Upbit quotation data. The desktop app supports a separate
  private account configuration through the macOS Keychain.
- Research, paper trading, and LIVE automation support any listed Upbit
  `KRW-<SYMBOL>` spot market validated against the live market catalog (up to
  20 distinct markets per collection/schedule/experiment/portfolio/paper
  session and up to 20 concurrent distinct-market LIVE automation sessions;
  `MAX_MODELS = 84`).
- Public research does not use a private API key or submit orders. The
  [trading service](../mcp_guide/live-trading-mcp.md) has separate authorization rules.
- Request files may name only typed IDs and documented local inputs. The CLI/MCP does
  not accept arbitrary SQL, shell commands, code, fetch URLs or general filesystem
  paths.

## Build and local root

Use the pinned repository toolchain. On the configured workstation:

```sh
export CARGO_TARGET_DIR=/Volumes/256.SSD/RustBuild/sky-backcraft
```

At process startup the binary initializes JSON tracing and installs the Rustls Ring
crypto provider exactly once, before constructing either direct Upbit Reqwest or RMCP
SDK HTTPS clients. A provider-install conflict is a startup failure rather than a
silent fallback.

Most commands accept `--data-root`; the default is `data`. A root contains:

```text
<data-root>/
├── lab.sqlite
├── raw/                  # content-addressed raw objects
│   └── .../
│       ├── body.json.gz
│       └── metadata.json
└── exports/              # immutable report packages created by jobs
```

SQLite uses one owner thread. Normal command completion closes the connection,
checkpoints WAL state and joins that thread before the process returns. Do not edit
`lab.sqlite`, raw objects, metadata, exports or marker files while the application is
running.

## Request files

`collect`, `plan`, `job`, `job-control`, `evidence-register`, `policy-write`,
`policy-query` and `history-query` accept JSON or TOML with `--request`. Files are
limited to 256 KiB. A `.toml` suffix selects TOML; other suffixes are parsed as JSON.
Unknown fields are rejected by the typed request contracts.

Minimal collection JSON:

```json
{
  "request_id": "collect-example-001",
  "markets": ["KRW-BTC"],
  "range": {
    "start": "2026-09-20T00:00:00Z",
    "end": "2026-09-21T00:00:00Z"
  },
  "data_resolution": "h1",
  "warmup_bars": 256,
  "completed_only": true
}
```

The range must be nonempty, aligned to the selected UTC candle grid and must not end
in the future. Collection supports one to twenty distinct markets and at most 200,000
grid rows including warmup. The evaluation interval is limited to exactly 366 days;
the limit check uses seconds, so a request that exceeds it by one hour reports an
excess of 3,600 seconds rather than rounding the excess to one day.

## Direct commands

### Probe

```sh
cargo run -p backcraft-cli -- probe \
  --market KRW-BTC \
  --interval h1 \
  --count 2 \
  --data-root data
```

`count` is `1..=199`. The client reserves one upstream row so a forming candle can be
removed within Upbit's 200-row maximum. `--no-save` disables database/raw publication;
otherwise the complete bounded response is stored before HTTP or payload rejection.

### Collect

```sh
cargo run -p backcraft-cli -- collect \
  --request requests/collect.json \
  --data-root data
```

Collection pages backward with an exclusive `to` cursor, persists raw bytes before
page/database references, commits checkpoints, normalizes/deduplicates rows, records
quality findings and freezes an immutable dataset. A `BLOCKED_DATA` dataset is stored
for inspection and the command exits with a typed data-gap error.

### Derive a dataset

```sh
cargo run -p backcraft-cli -- derive-dataset \
  --source <dataset-id> \
  --interval h4 \
  --data-root data
```

The target is `h1`, `h4` or `d1`. The source dataset is loaded by typed ID, resampled
deterministically from its observations and persisted with the source ID, derivation
version and constituent provenance. The command does not fetch replacement data.

### Register Evidence

```sh
cargo run -p backcraft-cli -- evidence-register \
  --request requests/evidence.json \
  --data-root data
```

The request must set `public_non_sensitive_ack=true`. Each version carries its body,
body hash, scope, timing, provenance, mapping version and weight multiplier. The tool
does not fetch, summarize or infer Evidence. A declared latest version does not become
historical point-in-time proof.

### Freeze a plan

```sh
cargo run -p backcraft-cli -- plan \
  --request requests/plan.json \
  --data-root data
```

The request is a `PlanRequest` containing a caller-owned `request_id` and a complete
`ExperimentSpec`. Planning validates every material assumption, loads immutable
datasets/Evidence, calculates admissions and freezes config/input digests. It does not
collect missing data, invent Evidence, adjust fees, shorten warmup or optimize strategy
parameters.

### Author and revise policies

Opening a data root seeds editable built-in policies for S1-S5, Buy-and-Hold and the
S1 coverage control. Their stable policy IDs are `builtin-s1`, `builtin-s2`,
`builtin-s3`, `builtin-s4`, `builtin-s5`, `builtin-buy-and-hold` and
`builtin-s1-coverage-control`. A user-created rules policy has family `OTHER`.

Create the runnable custom EMA-cross policy example:

```sh
cargo run -p backcraft-cli -- policy-write \
  --request docs/operator/examples/policy-create-custom.json \
  --data-root data
```

The result is one immutable `PolicyRevision`. Preserve its complete
`snapshot.reference`: `policy_id`, `revision_id` and `definition_digest`. Reusing the
same `request_id` with equivalent normalized input returns the same revision; reusing
it for different input is `CONFLICT`.

List current heads and page one policy's immutable history:

```sh
cargo run -p backcraft-cli -- policy-query \
  --request <list-request.json> --data-root data

cargo run -p backcraft-cli -- policy-query \
  --request <history-request.json> --data-root data
```

Request shapes: [policy_query](../../skill_backcraft/cli_skill_guide/policy_query.md).

A history request uses the deterministic policy ID derived from the create example's
request ID. To read an exact definition, use the full reference returned by create,
list or history:

```json
{
  "action": "get",
  "reference": {
    "policy_id": "<policy-id>",
    "revision_id": "<revision-id>",
    "definition_digest": "<64-character-lowercase-sha256>"
  }
}
```

Revisions use compare-and-set against the current head. Copy the exact definition from
`get`, change only the intended fields, use a new request ID and name the current head:

```json
{
  "action": "revise",
  "request_id": "policy-revise-example-002",
  "policy_id": "<policy-id>",
  "expected_parent_revision_id": "<current-head-revision-id>",
  "definition": { "<complete-policy-definition>": "required" }
}
```

A stale parent fails with `CONFLICT`; no earlier revision is overwritten. Built-in
families remain S1-S5/comparison metadata across revisions, while a custom `RULES`
policy remains family `OTHER`. Family is not revision identity and does not select a
mutable implementation.

The rules language is a finite typed JSON tree, not arbitrary code. It supports the
documented candle/EMA/SMA/RSI/volatility/prior-range indicators; finite numeric,
comparison, boolean and crossing expressions; up to eight state slots; ordered rules;
`HOLD` or bounded weight targets; and end-of-range or bounded decision-bar expiry.
The first matching rule wins. There are no loops, function calls, filesystem/network
access, dynamic SQL or shell execution. Definitions are capped at 64 KiB, 128 AST
nodes, depth 12, 16 indicators, 16 rules, eight states, 5,000 bars per window and
20,000 aggregate window slots.

### Freeze a policy-based v2 plan

Experiment schema `2.0` uses exact policy revisions instead of legacy strategy bodies:

```json
{
  "request_id": "plan-policy-example-001",
  "spec": {
    "schema_version": "2.0",
    "strategies": [],
    "policy_selections": [
      {
        "policy_id": "<policy-id>",
        "revision_id": "<revision-id>",
        "definition_digest": "<64-character-lowercase-sha256>"
      }
    ],
    "<all-other-ExperimentSpec-fields>": "remain explicit"
  }
}
```

Replace the placeholders with a returned reference and retain every other explicit
`ExperimentSpec` field shown by the normal plan request. Version `2.0` requires
`strategies=[]`; version `1.0` requires no `policy_selections`. Planning loads each
exact revision, rejects a missing or changed digest, preserves selection order, embeds
the complete immutable definitions in `ResolvedPlan.policy_revisions`, and writes the
same reference into every corresponding model admission. A later policy edit cannot
change a saved plan, retry or replay.

### Query run, job and policy usage history

Global history is newest-first with stable time/ID cursors:

```sh
cargo run -p backcraft-cli -- history-query \
  --request <runs-request.json> --data-root data

cargo run -p backcraft-cli -- history-query \
  --request <jobs-request.json> --data-root data
```

Request shapes: [history_query](../../skill_backcraft/cli_skill_guide/history_query.md).

`PolicyQuery` action `runs` accepts a complete policy revision reference and returns
only runs that froze that exact revision. Run entries include plan/input/semantic
identity, model outcome counts and every frozen policy reference. Job entries include
request ID, kind, current status, attempt count and current attempt ID. Continue with
the returned `next_cursor`; limits are `1..=100` and truncation is explicit.

Policy authoring (`policy_write`) and the read-only `policy_query` and
`history_query` are CLI-only tools (not on the Local or OAuth MCP): invoke them with
`backcraft call <tool>`. Policy-based runs use the
normal frozen-plan, durable-job and result/export paths.

### Submit a local job

```sh
cargo run -p backcraft-cli -- job \
  --request requests/job.json \
  --data-root data
```

`JobSubmission.payload.kind` is one of `COLLECT`, `BACKTEST`, `EXPORT` or `VERIFY`.
Local `job` waits until the current attempt is terminal. Submission is idempotent by
`request_id` plus normalized payload digest; reusing the request ID for different input
returns a conflict.

### Inspect, cancel or retry

Get one job:

```json
{"action":"get","job_id":"<opaque-job-id>"}
```

Request cancellation:

```json
{"action":"cancel","job_id":"<opaque-job-id>"}
```

Create a new attempt for a terminal job:

```json
{"action":"retry","job_id":"<opaque-job-id>"}
```

Run the control file with:

```sh
cargo run -p backcraft-cli -- job-control \
  --request requests/job-control.json \
  --data-root data
```

A queued cancellation can become terminal immediately. A running cancellation is a
durable request and becomes terminal only when the owned runner acknowledges it.
Retry never mutates an earlier attempt. After restart, an abandoned `RUNNING` attempt
is classified `INTERRUPTED`; it is not reported as completed.

`JobProgress.stage` is always present. `committed_records`, `count_unit` and
`last_committed_event_seq` are nullable because a queued attempt or a stage without a
committed count/sequence has no truthful numeric value. When present, `count_unit` is
one of `DATASET_ROWS`, `LEDGER_FACTS`, `ARTIFACTS` or `CHECKED_MODELS`; do not compare
counts that have different units.

### Receive a completed export

An `export_report` submission returns a durable job. Poll it with `job_control`
`{"action":"get","job_id":"<job-id>"}`. A completed or partial export attempt includes
an `artifacts` array and an `artifact_catalog_query`. Each artifact descriptor contains
the immutable `artifact_id`, `run_id`, safe `file_name`, media type, stored byte count,
stored SHA-256, optional decoded gzip byte count/hash, completion flag, and exact
`retrieval.tool_name` plus `retrieval.read_arguments`.

`artifact_query` is tagged by `action`:

```json
{"action":"list","run_id":"<run-id>"}
```

```json
{
  "action":"read",
  "artifact_id":"<artifact-id>",
  "expected_sha256":"<64-character-lowercase-sha256>",
  "offset":0,
  "limit":131072
}
```

The read limit is `1..=131072` bytes. A chunk is `HEX` encoded and returns its own
length/hash and `next_offset`; the caller must also verify the complete byte count and
whole-file SHA-256 from the descriptor. The standard-library receiver does that,
optionally verifies the decoded gzip identity, and publishes files without overwrite:

```sh
python3 scripts/python/download-export.py \
  --data-root data \
  --job-id <completed-export-job-id> \
  --output received-export
```

The receiver bootstraps `manifest.json` from the completed job, validates its run/scope,
and follows the v4 manifest's exact IDs and hashes for review/ledger. Job metadata is
cross-checked, never used to replace a bad v4 reference by filename. Legacy v1-v3
packages explicitly report catalog-based receipt and require a new export for corrected
references. All files are verified in a private staging directory before an exclusive
output-directory claim; publication uses no-clobber links. On failure, best-effort
rollback removes links whose inode still matches the staged file and preserves observed
replacements. Keep the output directory exclusive to this receiver while it runs;
publication is not a cross-process transaction. Use a new output directory.

The output path is client-local. No server filesystem path is exposed or accepted.

### Verify or replay an export

```sh
cargo run -p backcraft-cli -- verify-export --directory data/exports/<package>
cargo run -p backcraft-cli -- replay-export --directory data/exports/<package>
```

Both commands first enforce the package filename, hash, gzip and size contracts.
`verify-export` reconstructs accounting and links from facts. `replay-export` also
requires a replay-qualified complete package and checks the replay result. A non-PASS
validation exits nonzero.

### Backup and restore

Create a backup at a new destination:

```sh
cargo run -p backcraft-cli -- backup \
  --data-root data \
  --destination /path/to/new-backup
```

Restore into an explicit new root:

```sh
cargo run -p backcraft-cli -- restore \
  --backup /path/to/new-backup \
  --data-root /path/to/new-restored-root
```

Backup uses SQLite's online backup API, copies verified raw objects and artifacts,
writes a manifest, synchronizes files/directories and atomically promotes the new
directory. Restore holds the destination root's exclusive owner lock, rejects unsafe
or nonempty roots, verifies the backup manifest, hashes and dataset digests, and runs
independent verification over every restored finalized run bundle before success.

### Schemas

```sh
cargo run -p backcraft-cli -- schemas --out skill_backcraft/cli_skill_guide/schema
```

This command writes each tool's input schema to `tools/<tool>.json`, exactly as every
lane serves it, and the response and shared DTO schemas (results, ledgers, policy
definition/revision, reports) at the top level. It removes `tools/` files of retired tools;
generated files remain derived artifacts rather than policy authority.

## MCP server

Local (loopback) mode; it publishes the CLI endpoint `<data-root>/.cli-endpoint.json`:

```sh
cargo run -p backcraft-cli -- mcp-serve \
  --bind 127.0.0.1 \
  --port 8130 \
  --data-root data
```

There is no unauthenticated public mode: binding beyond loopback requires an authentication
mode such as OAuth (`--oauth --public-url`), and Local `/mcp` is loopback-only.

Endpoint rule: MCP = grant-gated live/account/automation/realtime-private tools
only; everything else is CLI. OAuth with remote trading lists exactly these 14
tools; OAuth without it and Local list `realtime_status` only. The 14 are: `live_status`,
`portfolio_overview`, `realtime_status`, `trading_control`, `live_order_control`, `automation_session_query`,
`automation_session_write`, `automation_adoption_write`,
`automation_capital_write`, `upbit_account_balances`, `upbit_order_chance`,
`upbit_order_get`, `upbit_orders_open`, `upbit_orders_closed`. Their server
instructions give the CLI-only count and the `backcraft` commands. Every other tool runs on the CLI endpoint
(`backcraft tools`, `backcraft tool-schema`, `backcraft call`; the desktop app or
server must be running and own the data root). Call `lab_status` on the CLI first;
its `lab_status.scope.private_api` and `lab_status.cli_only_tools` describe the
CLI lane (`UNAVAILABLE_ON_THIS_EXPOSURE`, empty); an MCP connection reads its grant
from `realtime_status.caller.private_api`.
The typed JSON research tools on the CLI include:

- `lab_status`
- `market_catalog_query`
- `market_microstructure_query`
- `probe_upbit`
- `collect_data`
- `dataset_query`
- `policy_query`
- `policy_delete_query`
- `policy_delete_write`
- `history_query`
- `run_backtests`
- `job_control`
- `result_query`
- `export_report`
- `artifact_query`
- `verify_run`
- `paper_session_query`
- `decision_analysis_query`

External Evidence registration via MCP (`evidence_register`) is retired and not
exposed. The authoring, sweep, paper-write, and maintenance tools
(`collection_schedule`, `daily_debrief_receipt`,
`paper_review_query`, `paper_session_write`, `plan_backtest`, `policy_write`,
`portfolio_backtest`, `preflight_backtest`, `research_suite`,
`resource_delete_preview`, `resource_hard_delete`, `storage_maintenance`) are
served on Desktop and the loopback CLI endpoint, not on Local or OAuth MCP. Private Upbit read (`automation_session_query`, including `approval_check`/
`adoption_policy`/`account_capital_cap`/`session_capital`; `live_status`;
`portfolio_overview`) and trading control
tools (`automation_session_write`, `automation_adoption_write`,
`automation_capital_write`, `trading_control`, `live_order_control`) require
Desktop authority or explicit OAuth trading scopes as documented in
[live-trading-mcp.md](../mcp_guide/live-trading-mcp.md). The CLI lane does not serve these
tools or `realtime_status` (it has no private trading access), so they are not in
`backcraft tools`.

Long work is submitted as a durable job. There is no progress stream: poll the opaque
job ID. Poll responses include the nullable, unit-tagged `JobProgress` described above.
Dataset pages are limited to 100 rows, result pages to 100 fact records, and public job
responses to 32 attempts with explicit truncation information.

`lab_status.jobs` exposes whether submission admission is open, whether the owned
runner is available, the active job ID, durable queued/running counts, and the fixed
compute/queue limits. The runner also polls durable work every second, so a lost
in-memory wake notification cannot strand a queued attempt.

`result_query` is a tagged request selected by `action`:

- `ledger` carries the existing bounded `query` for signals, orders, order events,
  fills, episodes or equity;
- `summary` carries `run_id` and returns every bounded model projection, including
  `initial_cash`, `terminal_equity`, `total_return_ratio`, `total_fees`, `fill_count`,
  `episode_count`, `closed_positions`, `open_positions`,
  `embedded_price_cost_quote`, or an explicit `financial_null_reason`;
- `costs` carries `run_id` plus `model_id` and returns the model cost projection.

`artifact_query` lists immutable artifact metadata by `run_id` or reads one
hash-pinned bounded chunk by `artifact_id`, expected SHA-256, offset and limit. Prefer
the retrieval arguments returned with the completed export job instead of constructing
them from a server path.

The transport contract is stateless JSON: no application session, GET event stream,
server request or progress notification is part of the product behavior. HTTP
keepalive connections remain transport resources and are separately bounded.

Selfcheck:

```sh
cargo run -p backcraft-cli -- mcp-selfcheck \
  --url http://127.0.0.1:8130/mcp
```

Selfcheck is tokenless and proves only initialize, discovery and one `realtime_status` call; it has no market, interval or count options and fails unless that call succeeds. It is
not full durable-job, accounting, export or public-client E2E proof.

### HTTPS trust boundary

- RMCP enables `reqwest-tls-no-provider`; the application owns provider installation.
- Rustls `0.23.45` is direct, with default features disabled and only `ring`, `std`
  and `tls12` enabled.
- Both pinned Reqwest versions use the same Ring provider.
- RMCP HTTPS uses `rustls-platform-verifier 0.7.0`. The lock includes trust backends
  for supported platforms; only macOS has been exercised in the current evidence.
- On macOS the native trust chain includes Security Framework `3.7.0`,
  security-framework-sys `2.17.0` and Core Foundation `0.10.1` through upstream safe
  wrappers.
- No AWS-LC, OpenSSL TLS provider, project-authored unsafe block or handwritten TLS FFI
  is part of this boundary.

## Resource and lifecycle behavior

The fixed source limits are:

| Resource | Limit |
| --- | ---: |
| Open connections | 16 |
| In-flight requests | 8 |
| Requests per second | 20 |
| Request body | 256 KiB |
| Response body | 512 KiB |
| Connection idle / absolute lifetime | 30 s / 120 s |
| Request / graceful shutdown deadline | 20 s / 30 s |
| Queued durable attempts / compute jobs | 8 / 1 |
| Attempts retained per job | 32 |
| Database commands | 32 |
| Dataset rows | 30,000 |
| Collection evaluation interval | 366 days / 31,622,400 seconds |
| Models per run | 21 |
| Fact events per model / run | 20,000 / 100,000 |
| Artifact read chunk | 128 KiB |
| Data root | 1 GiB |
| Export ledger compressed / decoded | 128 MiB / 512 MiB |

Overload is rejected; it is not hidden behind an unbounded queue. Successful dataset,
run, artifact/validation and attempt terminal publication use one SQLite transaction,
so a terminal attempt cannot point at a partially published result. Shutdown stops
admission, signals cancellation, closes owned transport connections, joins the HTTP
server and job runner, drains resources, closes SQLite and joins the owner thread.
Exceeding a deadline is a failure, not a successful cancellation report.

These are implemented contracts, not current load-test results.

Admission failures use a structured `RESOURCE_LIMIT` report. It contains
`request_size`, `active_limits`, and one `exceeded` item with requested, allowed,
excess and reduction conditions. `request_size.evaluation_seconds` and
`active_limits.collection_evaluation_seconds` carry exact seconds;
`evaluation_days` is only the ceiling-day convenience value.

## Failure and recovery notes

- `BLOCKED_EVIDENCE` is a legitimate research result, not zero return.
- `BLOCKED_DATA` preserves the dataset and quality findings for diagnosis. Dataset
  query presentation may classify a source gap as `CONFIRMED_TRADING_INTERRUPTION`,
  `COLLECTION_FAILURE` or `UNKNOWN` and attach reviewed Upbit maintenance source URLs.
  This presentation evidence never clears the stored error severity or changes the
  blocking dataset state.
- `OUTCOME_UNKNOWN` means an operation was admitted but its reply was lost. Read back
  the durable request/job ID before retrying.
- `INTERRUPTED` identifies a running attempt abandoned by process restart.
- Raw/object or export corruption is fail-closed. Do not edit hashes or catalogs to
  force acceptance.
- Automatic retries are bounded to explicitly approved transient collection cases.
  Interactive probes do not retry automatically, and HTTP 418 stops collection.

## Verification boundary

Run the canonical checks only when the source has settled:

```sh
cargo xtask ci
```

Report each runtime lane separately. Source/CI, native SQLite, local MCP, tunnel,
intended client, full three-market experiment, independent export verification and
performance measurements are different claims. The current application closure and
public E2E are pending; historical probe-baseline evidence is scoped separately.
This guide makes no current-fingerprint PASS
claim; latest full CI, matching-fingerprint financial rerun and the remaining
public/intended-client whole-goal E2E require separate receipts.
