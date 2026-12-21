---
name: backcraft-maintenance
description: Inspect Sky Backcraft DB, WAL and file usage; run requested backup, checkpoint or compact; perform single or batch deletes whose preview scope the user approved. Use for storage space, RESOURCE_LIMIT and resource cleanup. Does not start data collection, experiment runs or automatic scheduled deletion.
---

# Backcraft storage inspection and resource deletion

An inspection request stops at inspection and proposals. Backup, checkpoint and compact run within the
requested scope. Deletion is an **irreversible hard delete**: delete only what the user approved from an
actual preview, never widen an approved target to a new cascade scope, and do not ask again when the user
already approved that exact scope.

Use [backcraft-experiment](../backcraft-experiment/SKILL.md) to create data or runs,
[backcraft-results](../backcraft-results/SKILL.md) to analyze what remains, and
[backcraft-connect](../backcraft-connect/SKILL.md) for connection questions.

## Surfaces

All tools here are on the CLI lane: `backcraft call <tool> --request <file | ->` on the server host (manual
[CLI.md](../cli_skill_guide/CLI.md)). Check actions with `backcraft tools` and `backcraft tool-schema <tool> --action <name>`;
the typed action wins over a stale summary. Save each preview response to a file and pass it unchanged.
Storage work never needs `trading:control` or an OAuth re-approval (which would open the send switch).
Without a shell on the server host, hand the exact command and typed request JSON to the host executor,
request a delete only after the preview scope is approved, and **never** include trading tokens, Upbit API
keys, or owner approval codes in the handoff. While a server owns the data root never run
`backcraft storage-maintenance`, `backup`, `restore` or other direct-open commands against it, and never
modify or delete SQLite or raw files by hand.

## 1. Inspect

1. CLI [lab_status](../cli_skill_guide/lab_status.md), then [storage_maintenance](../cli_skill_guide/storage_maintenance.md)
   `usage`. Read `allocated`/`live`/`reusable`/`wal`/limit bytes (defaults: SQLite 8 GiB, data root 16 GiB)
   with `effective_db_bytes = allocated_bytes + wal_bytes` and `effective_utilization`. Reusable bytes still
   count against admission; a small `live_bytes` does not mean writes are allowed.
2. Trend: `growth` with a caller-kept earlier `sample` of the same `database_scope_digest`; no
   `comparison` means a first observation, not zero change.
3. Physical diagnostics without changes: `health_diagnostics` (pages, freelist, per-table allocation, WAL
   lag, sealed-ledger reclaim headroom).
4. `RESOURCE_LIMIT` names the limit, allowance, usage, stage and remedy. Follow the remedy; never retry
   without one.

## 2. Backup, WAL and shrink

- Backup: `create_backup` with a `request_id`; list with `list_backups`; check the receipt's id, bytes,
  `manifest_digest`, `source_identity_digest`. A backup is not a download or a verified restore. Never pass
  a filesystem path. On `OUTCOME_UNKNOWN` reuse the same `request_id` and read back (`list_backups`,
  `job_control(get)`); never resubmit under a new ID.
- WAL: `checkpoint` (`PASSIVE`/`RESTART`/`TRUNCATE`); report `busy`/`busy_reason` and frames as they are.
  Never force-close readers or hammer the call.
- Shrink: `compact` (checkpoint → VACUUM → checkpoint → integrity check); require integrity `ok`, report
  `reclaimed_bytes`. Do not compact after every delete. The `vacuumed` field of a delete means checkpoint,
  not a shrink.
- These may be refused while compute or collection runs. Never cancel work to make room; retry a bounded
  number of times or report why you wait.

## 3. Find candidates

- Use [history_query](../cli_skill_guide/history_query.md) (`runs`/`jobs`), [dataset_query](../cli_skill_guide/dataset_query.md),
  [policy_query](../cli_skill_guide/policy_query.md), and `storage_maintenance` `retention_candidates` (a proposal with
  previews; criteria follow the user). A listed candidate is not approval.
- Typical: `FAILED`/`INTERRUPTED` attempts, unreferenced runs, duplicate datasets. The user's own research
  material is theirs to value: never propose it just because it is old.
- Cascades: deleting a run deletes the job and attempt history that produced it; deleting a dataset deletes
  derived datasets, plans containing it, their runs and producing jobs. Nothing cascades back from a run to
  datasets or policies. Shared raw data with live references is retained and shown as such.
- Active jobs block deletion even with cascade. Inputs of queued/running jobs and linked run/export
  resources are protected until the worker's last storage use ends; a cancel request alone does not lift it.
  Cancel only within the requested scope and confirm termination. Never bypass a scheduler-owned recovery
  job; use the schedule's pause/get path.

## 4. Preview → approval → delete

1. [resource_delete_preview](../cli_skill_guide/resource_delete_preview.md): targets, cascade groups, blockers,
   retained shared resources, reclaimable bytes and `expires_at` (600 s).
2. **Show the cascade groups and blockers to the user as they are**, including every run a dataset or
   policy delete takes with it.
3. Confirm approval of those concrete targets and that cascade scope. For a general cleanup request,
   prepare the preview first and ask the user to fix the scope.
4. [resource_hard_delete](../cli_skill_guide/resource_hard_delete.md) with the full preview and its cascade. Never edit
   `scope_digest`, `expires_at` or `confirmation_token`; an expired or changed scope is refused, so issue a new
   preview, even for the same target.
5. Report `deleted_db_rows`, `deleted_files`, `deleted_file_bytes`, and confirm retained resources are still
   readable (`result_query`, `dataset_query`).

Batch: `hard_delete_batch` takes 1–8 approved `{preview, cascade}` pairs. Overlapping scopes make later
previews stale, so do not batch them. A batch runs in order, stops on failure and is **not** atomic: earlier
deletes stay deleted. On an error or lost response never resend the batch: check each original target with
its own read tool (`dataset_query(get)`, `job_control(get)`, `collection_schedule(get)`,
`portfolio_backtest(get)`, full policy-list pagination) and report alive / absent / unreadable separately.
Absence from one page or a failed read is not a completed delete, and lost row/file/byte counts are never
estimated. Retry remaining targets only in scope, with a new approved preview.

Policies: [policy_delete_query](../cli_skill_guide/policy_delete_query.md) (`inventory`/`preview`/`audit`) and
[policy_delete_write](../cli_skill_guide/policy_delete_write.md) (`delete`). A policy used by an active paper or
`LIVE` session (`ACTIVE_REFERENCED`) is blocked; one used only by past runs (`HISTORICAL_ONLY`) is deleted only
after the explicit confirmation phrase and cascade approval. A deleted builtin policy is not restored on
restart; the operator runs `backcraft reseed-policies`. Never start a `MOCK` automation session (retired).

## Boundaries

- No automatic scheduled deletion or TTL policies; only approved bounded batches.
- Never delete source files or change job state to lift a delete block. A missing input on submit/retry is a
  failure, not an empty success. A new skill does not mean an old server has input protection deployed
  ([input protection](../../docs/mcp_guide/recorded-decisions-and-input-lifetime-2026-10-24.md)).

## Report

Storage figures inspected; targets deleted and kept; rows, files and bytes reclaimed; post-delete
reachability; unexecuted proposals left as proposals. Semantics: [data dictionary](../../docs/operator/data-dictionary.md),
[delete preview](../cli_skill_guide/schema/delete-preview.json),
[maintenance result](../cli_skill_guide/schema/storage-maintenance-result.json), [operator guide](../../docs/operator/operator-guide.md).
