# `resource_delete_preview` — CLI usage

`resource_delete_preview` computes and shows the exact scope of a hard delete of one registered resource
(read-only, deletes nothing). The response holds the dependent resources deleted with it (`cascade`),
references that block the delete (`blockers`), shared resources that stay (`retained_shared`), file bytes to
reclaim, and a `confirmation_token` that expires after 600 s. This **whole** response is the input of the next
step, `resource_hard_delete` (`cli-resource_hard_delete.md`), or of `storage_maintenance`'s `hard_delete_batch`.
Find delete candidates with MCP `history_query`/`dataset_query`/`policy_query` and `storage_maintenance`'s
`retention_candidates`.

Not in the public MCP list. Run it with `backcraft call resource_delete_preview --request <file | ->`.

## Request shape (distinguished by `kind`)

It uses a `kind` tag, not an action. `backcraft tool-schema resource_delete_preview --action <kind>` narrows the
schema to that kind (`--action` selects by the tool's single tag, whatever its name); an unknown value fails
with `INVALID_CONFIG: tool resource_delete_preview has no kind …; its kinds are: policy, dataset, …`.

| `kind` | ID field |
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

Response fields: `resource`, `scope_digest`, `cascade_required`, `blockers[]` (`class`: `active_job` /
`live_reference` / `protected_reference`, `reason`, `reference`), `cascade[]` (`kind`, `count`, up to 20
`examples`), `retained_shared[]`, `db_row_estimate`, `exclusive_file_count`, `reclaimable_file_bytes`,
`irreversible` (always `true`), `expires_at`, `confirmation_token`.

- `live_reference`: can be deleted together with `cascade:true` (e.g. the job history that made a run).
- `active_job`, `protected_reference`: cannot be deleted even with cascade. A queued/running job blocks until
  it ends; lineage a research suite retains blocks until the suite is deleted first.

## Example 1. Blocked schedule — no cascade needed

```sh
echo '{"kind":"schedule","schedule_id":"schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"}' \
  | backcraft call resource_delete_preview --request - > preview.json
```

Actual response:

```json
{"resource":{"kind":"schedule","schedule_id":"schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"},
 "blockers":[],"cascade":[{"count":1,"examples":["schedule-85c2e500…"],"kind":"schedule"}],
 "cascade_required":false,"db_row_estimate":2,"exclusive_file_count":0,"reclaimable_file_bytes":0,
 "retained_shared":[{"count":1,"kind":"job"},{"count":1,"kind":"attempt"}],
 "irreversible":true,"expires_at":"2026-12-09T03:42:29.342378Z",
 "scope_digest":"7783f3e71636372be437aa5d47f21235fabc13fa442fabb51fa9f4461d24473e",
 "confirmation_token":"503593fa7b589d4abfb6bfc376a80a3738c431e8d01e8ef2eb5a431437efaeed"}
```

## Example 2. run — cascade needed

Actual response (abridged) for `{"kind":"run","run_id":"run-607d156c80d9738b2d4cc80c252d33a63d6f904bbbda89c31231278d0efb41cf"}`:
`"cascade_required":true`, `blockers:[{"class":"live_reference","reason":"the producing job attempt records this run as its output; cascade removes the job history","reference":"job-c2130267…"}]`,
`cascade`: job 1, attempt 1, run 1, artifact 1. `retained_shared`: plan 1, policy 2. `reclaimable_file_bytes` 235993.
Deleting a run also deletes the job and attempt history that made it. Plans and policies stay.

## Example 3. Policy — large cascade

Actual `cascade` for a heavily referenced policy (`{"kind":"policy","policy_id":"policy-350dc162…"}`): policy 1,
policy_revision 1, plan 11, job 9, attempt 9, run 9, artifact 9 (`db_row_estimate` 132). Deleting a policy also deletes
the plans and runs that used it. Do not hide this list; show it to the user as is.

Next step (all examples): show `cascade` and `blockers` to the user and get approval for that exact scope.
Once approved, send the whole response to `resource_hard_delete` within 600 s. After that, preview again.

## Common errors

- `INVALID_CONFIG: unknown schedule ID for deletion: schedule-…`: the ID was already deleted or does not exist.
- `INVALID_CONFIG: PolicyId must contain 1..96 ASCII letters, digits, hyphens or underscores` (`code -32602`):
  malformed ID (e.g. a value containing spaces).

## When you need more schema

`backcraft tool-schema resource_delete_preview --action run` (778 bytes; 784 to 792 bytes for the other kinds measured);
without `--action` 4,392 bytes.

## Safety rules

- A preview is not delete approval. Do not delete just because candidates were shown.
- For policy deletes that need policy-only inventory, audit or a confirmation phrase, there is also the MCP
  `policy_delete_query`/`policy_delete_write` path (policies referenced by active paper or LIVE sessions are blocked).
- A deleted builtin policy (S1~S5 etc.) is not restored automatically. The operator's `backcraft reseed-policies` is required.
