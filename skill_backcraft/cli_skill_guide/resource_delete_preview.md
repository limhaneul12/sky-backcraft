# resource_delete_preview

Compute the exact scope of an irreversible hard delete of one registered resource: dependents deleted
with it, references that block it, shared rows that stay, reclaimable files, and a confirmation token
that expires after 600 s. Deletes nothing.

Side effect: read.

## Request

Tagged by `kind`, not `action` (`backcraft tool-schema resource_delete_preview --action <kind>` still
narrows it):

| `kind` | id field |
|---|---|
| `policy` | `policy_id` |
| `dataset` | `dataset_id` |
| `job` | `job_id` |
| `run` | `run_id` |
| `evidence_snapshot` | `snapshot_id` |
| `artifact` | `artifact_id` |
| `suite` | `suite_id` |
| `schedule` | `schedule_id` |
| `backup` | `backup_id` |
| `paper_session` | `session_id` |

## Example

```json
{"kind": "schedule", "schedule_id": "schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"}
```

```text
{"resource":{"kind":"schedule","schedule_id":"schedule-85c2…"},
 "blockers":[],"cascade":[{"count":1,"examples":["schedule-85c2…"],"kind":"schedule"}],
 "cascade_required":false,"db_row_estimate":2,"exclusive_file_count":0,"reclaimable_file_bytes":0,
 "retained_shared":[{"count":1,"kind":"job"},{"count":1,"kind":"attempt"}],
 "irreversible":true,"expires_at":"2026-12-09T03:42:29.342378Z",
 "scope_digest":"7783f3e7…","confirmation_token":"503593fa…"}
```

## Notes

- `blockers[].class`: `live_reference` can go with `cascade:true` (for example the job history that
  produced a run); `active_job` and `protected_reference` cannot be deleted even with cascade. A queued
  or running job blocks until it ends; lineage a research suite retains blocks until the suite is
  deleted.
- Deleting a run also deletes the job and attempt that produced it; plans and policies stay. Deleting a
  policy also deletes the plans and runs that used it. Show `cascade` and `blockers` to the user as
  they are and get approval for that exact scope.
- After approval, send the whole reply unchanged to [`resource_hard_delete`](resource_hard_delete.md)
  (or several to `storage_maintenance` `hard_delete_batch`) within 600 s; otherwise preview again.
- A preview is not approval. Candidates: `history_query`, `dataset_query`, `policy_query`,
  `storage_maintenance` `retention_candidates`.
- Policy-only deletion with an inventory and a confirmation phrase: `policy_delete_write`. A deleted
  builtin policy comes back only with the operator's `backcraft reseed-policies`.

## Errors

- `INVALID_CONFIG: unknown schedule ID for deletion: …`: already deleted or never existed.
- `INVALID_CONFIG: PolicyId must contain 1..96 ASCII letters, digits, hyphens or underscores` (`-32602`)

Schema: [`schema/tools/resource_delete_preview.json`](schema/tools/resource_delete_preview.json).
