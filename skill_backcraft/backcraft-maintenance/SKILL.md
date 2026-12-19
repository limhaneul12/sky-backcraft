---
name: backcraft-maintenance
description: Inspect Sky Backcraft DB, WAL and file usage; run requested backup, checkpoint or compact; perform single or batch deletes whose preview scope the user approved. Use for storage space, RESOURCE_LIMIT and resource cleanup. Does not start data collection, experiment runs or automatic scheduled deletion.
---

# Backcraft storage inspection and resource deletion

If asked only to inspect, stop at inspection and proposals. Run backup, checkpoint and compact
within the requested scope. Deletion is an **irreversible hard delete**. Delete (single or batch)
only with user approval of the actual preview scope. If the user already explicitly approved that
same scope, do not ask again. Do not widen an approved target to a new cascade scope.

## Connect and check storage state

- First verify live exposed tools and their actual action/schema from the connected MCP, then read `lab_status` (`scope.private_api`, `cli_only_tools`) and `storage_maintenance(action="usage")`. Storage inspection and maintenance use `scope="mcp"` (or local CLI) and never require `trading:control` or full-trading OAuth re-approval (which turns the shared managed live-order send switch ON). If this skill's three tools are in `lab_status.cli_only_tools`, follow "Tools run through the CLI" below. If a tool summary carries a stale description, the current typed action is authoritative. `sqlite` separates
  `allocated/live/reusable/wal/limit_bytes` (default SQLite limit `8 GiB`, whole data root `16 GiB`).
- `reusable_bytes` is reused by the next writes but does not disappear from admission capacity. Read usage's `main_db_utilization`, `effective_db_bytes=allocated_bytes+wal_bytes`, `effective_utilization` together with the raw/sealed ledger/exports/backup/whole data root limits. Do not conclude writes are allowed just because `live_bytes` is small.
- For a growth trend use `storage_maintenance({action:"growth", earlier?})`. It stores no sample on the server and does not change SQLite/WAL state; it returns current exact integer bytes (`sample`: `observed_at_utc`, `database_scope_digest`, `usage`). Pass a caller-kept earlier `sample` with the same `database_scope_digest` as `earlier` to get `comparison` (`elapsed_nanoseconds`, signed `delta_bytes` (negative = shrink), `bytes_per_second`). Absent `comparison` means first observation, not a zero-byte change.
- For non-destructive physical diagnostics use `storage_maintenance({action:"health_diagnostics"})`. Without checkpoint, VACUUM, truncate or schema change it reads `page_size`/`total_pages`/`freelist_pages`, per-table/index allocation (`tables`), `wal_health` from `PRAGMA wal_checkpoint(NOOP)` (`wal_bytes`/`total_frames`/`checkpointed_frames`/`uncheckpointed_frame_lag`/`busy`), and sealed-ledger reclaim headroom (`ledger_health`: `runs_detail_count`/`runs_sealed_count`/`runs_compacted_count`/`uncompacted_sealed_runs`/`reclaimable_detail_rows`/`reclaimable_estimated_bytes`). If a server owns the root, call it with `backcraft call storage_maintenance`; only when no server owns the root may you also query it with `backcraft storage-maintenance`, which opens the root directly.
- If a running server owns the same data root, use `backcraft call`/`tools`/`tool-schema` (which send requests to that server) or MCP. Do not run `backcraft storage-maintenance`, `backup`, `restore` or other direct-open commands against that root, and do not modify or delete SQLite/raw files directly (`backcraft daily-debrief-receipt` auto-routes via `.cli-endpoint.json` when a server runs and opens SQLite directly only when offline).
- On any path, a `RESOURCE_LIMIT` failure carries the limit name, allowance, usage, stage and
  remedy (RESOURCE_LIMIT and INVALID_CONFIG are passed through verbatim).
  Follow the remedy as given. Do not keep retrying without a remedy.

## Tools run through the CLI

- `storage_maintenance`, `resource_delete_preview`, `resource_hard_delete` are not in the public MCP list (`lab_status.cli_only_tools`). Run them with the `backcraft` CLI in a shell on the server's computer. On a connection whose `cli_only_tools` is empty, call them over MCP directly. Call read tools such as `history_query`, `dataset_query`, `policy_query`, `job_control` over MCP; the same names also work with `backcraft call`. `lab_status.deletion.reachable_via` gives the delete-tool path (`mcp`, `backcraft call`, or `none` on a public unauthenticated connection).
- If `backcraft` is not on `PATH`, the desktop app's copy is `~/Applications/Sky Backcraft.app/Contents/MacOS/backcraft`.
- `backcraft tools`: one line per tool with name, `read`/`write`/`destructive`, summary.
- `backcraft tool-schema <tool> [--action <name>] [--pretty]`: input JSON Schema on one line (`--pretty` indents). `--action` selects by the tool's single tag, so `resource_delete_preview --action run` keeps the `kind: run` variant.
- `backcraft call <tool> --request <file | -> [--pretty]`: write the request JSON to a temp file and pass the path, or pass it on stdin with `--request -`. Save a preview response to a file and put it unchanged into the next request. Success writes one line of result JSON to stdout with exit code 0 (`--pretty` indents). A tool error writes JSON to stderr (always `{"tool","code","error","hint"}`, where `code` is the JSON-RPC code for a protocol error such as a malformed request (-32602), `null` for a tool error; an argument that does not parse carries `hint.error_code:"CONTRACT_PARSE"` and `hint.offending_field`) with exit code 1.
- The data root is `--data-root`, else a non-empty `BACKCRAFT_DATA_ROOT`, else `data` if a server runs there (`data/.cli-endpoint.json` exists), else the desktop app's root `~/Library/Application Support/Sky Backcraft/research` if its server runs, so the desktop app needs no flag or variable. The CLI finds the running server through that root's `.cli-endpoint.json`. With no server you get `NETWORK_UNAVAILABLE: no running backcraft server owns data root …`; tell the user. If HTTP proxy variables are set, `NO_PROXY=127.0.0.1` is required.
- Before the first call of a tool, read its document: [storage_maintenance](references/cli-storage_maintenance.md), [resource_delete_preview](references/cli-resource_delete_preview.md), [resource_hard_delete](references/cli-resource_hard_delete.md).
- Separate CLI-capable host agents (which run `backcraft tools`, `backcraft tool-schema`, and `backcraft call` on the server host) from remote-MCP-only agents: an agent without a shell on the server host delegates CLI-only steps to the designated host executor with the exact command and typed request JSON and asks them to paste back the result. Do not pretend to have run it or substitute another MCP tool, and **never** include trading tokens, Upbit API keys, or owner approval codes in handoff artifacts. Even then, request a delete only after the preview scope is approved.

## Backup, WAL and physical shrink

- For a backup request use `storage_maintenance({action:"create_backup",request_id})`; list with `list_backups`. On uncertain outcomes (`OUTCOME_UNKNOWN`/timeout), reuse the original `request_id` and perform durable readback (`list_backups` / `job_control(get)` / `action: "request"` where supported) instead of submitting under a new ID. Check the server-managed receipt's id/bytes/manifest_digest/source_identity_digest. Creating a backup is not a client download and not a completed restore verification. Do not submit an arbitrary filesystem path.
- If WAL cleanup is requested, use `{action:"checkpoint",mode:"PASSIVE"|"RESTART"|"TRUNCATE"}`. Read `busy`, `busy_reason`, log_frames/checkpointed_frames and before/after. Report WAL0 or SQLITE_BUSY after TRUNCATE as is; do not force-close readers or call again rapidly.
- For a request to shrink the file itself use `{action:"compact"}`. The server runs checkpoint→VACUUM→final checkpoint→integrity check. Check that the returned integrity is ok and read reclaimed_bytes. Do not compact after every delete.
- checkpoint/compact/batch delete may be rejected while compute/collection is running. Do not cancel work on your own to inspect capacity. Check job state and retry a bounded number of times once allowed, or report why you are waiting.

## Finding delete targets

- Identify candidates by period and status with `history_query(runs/jobs)`, `dataset_query(list)`, `policy_query(list)`.
  Typical candidates: `FAILED`/`INTERRUPTED` attempts, experiment runs no longer referenced,
  duplicate collected datasets.
- Cascade direction follows the implemented contract. **Deleting a run also deletes the job and
  attempt history that produced it**, and **deleting a dataset cascades to derived datasets, plans
  containing it, those plans' runs and the producing jobs**. Datasets and policies are not
  deleted automatically in reverse from a run delete.
- Shared raw responses and observations are kept while live references exist and show as retained
  items in the preview.
- `storage_maintenance(action="retention_candidates",cutoff,keep_recent,offset,limit)` is a proposal that includes previews. cutoff/retention criteria follow the user's request. A candidate appearing is not delete approval.
- Active (queued/running) jobs are rejected even with cascade. Cancel only when stopping them is within the requested scope, and confirm terminal. Do not bypass a scheduler-owned recovery job with direct cancel/retry/delete; follow the schedule pause/get path and protected references.

## Preview → approval → execute

1. Call `resource_delete_preview({kind, ...id})`. The response holds the delete targets,
   cascade groups, blocking references (blockers), retained shared resources, reclaimable file bytes
   and `expires_at` (600 s).
2. **Show the cascade groups and blockers to the user as is.** Especially for dataset or policy
   deletes, do not hide the list of runs deleted with them.
3. Confirm the user approved the concrete preview targets and cascade scope. Presenting candidates is not approval. If a general cleanup request has no exact delete scope, prepare the preview first and ask the user to fix the scope.
4. Call `resource_hard_delete({preview: <full response>, cascade: <per preview>})`.
   Do not modify the preview's `scope_digest`, `expires_at` or `confirmation_token`. If the scope
   changed or the preview expired, the server rejects it; issue a new one.
5. Report the result's `deleted_db_rows`/`deleted_files`/`deleted_file_bytes`, and confirm the
   retained resources are still reachable via `result_query`/`dataset_query`.

Multiple approved targets can go through `{action:"hard_delete_batch",requests:[{preview,cascade},...]}`.
The current limit is 1–8 requests, each needing its full preview and its own cascade approval.
If scopes overlap, an earlier delete can make a later preview stale, so do not batch them as is.
A batch runs sequentially and stops on failure; it is **not an atomic transaction that rolls back
earlier deletes**. The final maintenance of a successful batch is one checkpoint.

On error or a lost response, do not resend the batch. Keep the original previews' exact resource
kind/id and cascade lists and check existence with each resource's real read tool, for example
dataset_query(get), job_control(get), collection_schedule(get), portfolio_backtest(get), or full
pagination of the policy list. Absence from one page, or a failed lookup, is not a completed
delete. Report currently alive / clearly absent / unreadable separately. No public durable history
restores delete results, so do not restore or estimate the exact rows/files/bytes of a lost
DeleteOutcome. If only a status check was requested, stop here. Retry remaining targets only if
that is within the requested scope, with a new preview whose changed scope, expiry and approval you
confirm. Do not report a partial delete as all succeeded or all rolled back.

## Boundaries and cautions

- After a delete, DB space returns to the freelist and is reused by later writes. The existing `vacuumed` field means checkpoint; do not report it as a physical VACUUM or a completed file shrink. Read shrink evidence from an explicit compact result.
- A deleted builtin policy (S1~S5 etc.) is not restored automatically on restart. Tell the user that
  restoring requires the operator to run `backcraft reseed-policies`.
- For policy-only inventory, delete preview, audit history and approved delete you can use the `policy_delete_query` (`inventory`/`preview`/`audit`) and `policy_delete_write` (`delete`) contracts. A policy referenced by an active realtime paper (`paper_session_write`) or `LIVE` automation (`automation_session_write`, `LIVE` only — `MOCK` creation is retired, never start it) session (`ACTIVE_REFERENCED`) is blocked; a policy referenced only by past runs (`HISTORICAL_ONLY`) is deleted only after the explicit confirmation phrase and cascade approval.
- External Evidence registration through MCP is retired and not provided (existing stored evidence rows stay protected as active job inputs).
- After the preview expires (600 s), issue a new one even for the same target before executing. Do
  not retry with an expired token.
- Approved bounded batches are supported. Do not invent automatic scheduled deletion or TTL policies.
- Real research material (runs, policies, datasets the user made) is the user's to value.
  Do not list it for deletion because it is "old".

The completion report (in the user's language) states separately the storage figures inspected, targets deleted and kept,
rows/files/bytes reclaimed, and post-delete reachability results. Leave unexecuted proposals as
proposals.

## Delete protection for job inputs

On the currently deployed server, datasets, plans, raw, policies and evidence used by Queued/Running
jobs, and linked run/export resources, are protected from direct, cascade and batch delete. A cancel
request on a Running job alone does not lift protection; it holds until the worker's last storage use
ends. If a new consuming job appears after the preview, execution re-checks, so do not bypass with the old preview.

Do not delete source files or change job state directly to lift a delete block. Cancel jobs only
within the user's requested scope and confirm actual termination and a new preview. Submit/retry must
pass input existence and file verification; do not read a failure from a missing input as success or an empty result.
Input protection follows the [recorded decisions and input protection contract](../../docs/recorded-decisions-and-input-lifetime-2026-10-24.md);
do not claim that a new skill alone means an old production server has the protection deployed.

## Read only what you need

The relative paths below exist inside this repository. If only the skill was moved to another
environment, check the actual MCP schema (`backcraft tool-schema` for CLI-only tools), and state the limitation if a needed document/tool is missing.

- Storage and delete semantics: the storage accounting and hard delete sections of the
  [data dictionary](../../docs/data-dictionary.md).
- Delete contract schemas: [delete-resource](../../docs/schema/delete-resource.json),
  [delete-preview](../../docs/schema/delete-preview.json),
  [hard-delete-request](../../docs/schema/hard-delete-request.json).
- Maintenance action/result: [storage-maintenance-action](../../docs/schema/storage-maintenance-action.json), [storage-maintenance-result](../../docs/schema/storage-maintenance-result.json).
- Operational capacity policy: [operator guide](../../docs/operator-guide.md).
- To run experiments read [backcraft-experiment](../backcraft-experiment/SKILL.md);
  to analyze remaining material read [backcraft-results](../backcraft-results/SKILL.md);
  for OAuth scopes and CLI/MCP connection checks read [backcraft-connect](../backcraft-connect/SKILL.md).
