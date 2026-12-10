# `resource_hard_delete` — CLI usage

`resource_hard_delete` actually deletes the scope checked with `resource_delete_preview` (`cli-resource_delete_preview.md`)
and approved by the user (destructive, irreversible). DB rows and files used only by that resource are really deleted.
It is rejected if the preview expired (600 s) or the scope changed in between. A queued/running job cannot be
deleted even with cascade. Handle several with `storage_maintenance`'s `hard_delete_batch` (1~8). Report the result's
row/file counts and confirm the kept resources are still readable via MCP `result_query`, `dataset_query` etc.

Not in the public MCP list. Run it with `backcraft call resource_hard_delete --request <file | ->`.

## Request shape

`{"preview": <whole preview response>, "cascade": true|false}`. No action.

- Put `preview` in exactly as received. The server recomputes the scope of `resource` and the token from its
  own `scope_digest` and `cascade_required` plus the sent `expires_at`, so changing `resource`, `scope_digest`,
  `expires_at` or `confirmation_token` is rejected. The other fields (including the sent `cascade_required`)
  are informational and not checked.
- `cascade`: must be `true` if the preview's `cascade_required` is `true`. Send `true` only when the user
  approved that cascade scope.

## Example — piping the preview

```sh
echo '{"kind":"schedule","schedule_id":"schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"}' \
  | backcraft call resource_delete_preview --request - > preview.json
# After showing preview.json's cascade/blockers to the user and getting approval:
python3 -c 'import json,sys; json.dump({"preview": json.load(open("preview.json")), "cascade": False}, sys.stdout)' \
  | backcraft call resource_hard_delete --request -
```

Actual response:

```json
{"resource":{"kind":"schedule","schedule_id":"schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"},
 "deleted_db_rows":2,"deleted_files":0,"deleted_file_bytes":0,"retained_shared_raw_objects":0,"vacuumed":true}
```

A run that needed cascade (`cli-resource_delete_preview.md` example 2), sent with `"cascade": true`, actually returned
`"deleted_db_rows":14,"deleted_files":1,"deleted_file_bytes":235993`.

Next step: report `deleted_db_rows`/`deleted_files`/`deleted_file_bytes`. `vacuumed` means checkpoint,
not file shrink. If a file shrink is needed, run `storage_maintenance`'s `compact` separately.

## Common errors

- `CONFLICT: live references block this delete; pass cascade after reviewing the preview`:
  a `cascade_required:true` preview was sent with `cascade:false`. Show the scope to the user and resend with
  `true` only on approval.
- `CONFLICT: delete confirmation token does not match the preview`: the preview's `confirmation_token`
  or `expires_at` was changed. Use the preview as received.
- `CONFLICT: delete scope changed since the preview; request a new preview`: the scope changed after the
  preview (observed: a new revision created after a policy preview). Make a new preview and get the changed scope approved again.
- Expired preview: see the "Expiry" section below.
- `INVALID_CONFIG: unknown schedule ID for deletion: …`: the resource is already deleted. If you resent after
  losing the response, the delete may already have completed. Check existence with the resource's read tool,
  and do not estimate the row/file counts of the lost `DeleteOutcome`.
- For these conflicts the hint's `minimal_fix_hint` says to re-read the current state of the resource named in
  the message; the message body above tells you which case it is.

## Expiry

A preview is valid only until `expires_at` (600 s after issue). Actual result of sending a backup preview
unchanged 600 s after receiving it (exit code 1):

```json
{"error":"CONFLICT: delete preview confirmation expired; request a new preview",
 "hint":{"error_code":"CONFLICT","retryable":false,"minimal_fix_hint":"..."},"tool":"resource_hard_delete"}
```

Resending with only `expires_at` extended is rejected as a token mismatch. Get a new preview for the same target,
confirm the scope (`cascade`, `blockers`) matches what was approved, then execute. If the scope differs, get approval again.
If approval and execution may be far apart, get the preview right before executing.

## When you need more schema

`backcraft tool-schema resource_hard_delete` (6,663 bytes; it has no tagged variants, so `--action` is refused).

## Safety rules

- Irreversible. Execute only with user approval of the actual preview scope.
- Do not widen an approved target to a new cascade scope. If the scope changes, ask again.
- Do not resend when the response is lost. Check state with each resource's read tool.
- Informational preview fields (e.g. `db_row_estimate`, `blockers`, `cascade`) are not bound, so changing them is
  not rejected. The server deletes only its recomputed scope, so safety is unaffected, but do not edit the preview.
