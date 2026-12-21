# resource_hard_delete

Execute a hard delete that [`resource_delete_preview`](resource_delete_preview.md) previewed and the
user approved. Rows and files used only by that resource are really removed.

Side effect: destructive, irreversible.

## Request

`{"preview": <the whole preview reply>, "cascade": true|false}`; no action.

- Send `preview` exactly as received. The server recomputes the scope from `resource` and checks
  `scope_digest`, `expires_at` and `confirmation_token`; changing any of them is refused. Other fields
  are informational, but do not edit them either.
- `cascade` must be `true` when the preview says `cascade_required:true`, and only when the user
  approved that cascade.

## Example

```json
{
  "preview": {
    "resource": {"kind": "schedule", "schedule_id": "schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"},
    "blockers": [],
    "cascade": [{"count": 1, "examples": ["schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"], "kind": "schedule"}],
    "cascade_required": false,
    "db_row_estimate": 2,
    "exclusive_file_count": 0,
    "reclaimable_file_bytes": 0,
    "retained_shared": [{"count": 1, "kind": "job"}, {"count": 1, "kind": "attempt"}],
    "irreversible": true,
    "expires_at": "2026-12-09T03:42:29.342378Z",
    "scope_digest": "7783f3e71636372be437aa5d47f21235fabc13fa442fabb51fa9f4461d24473e",
    "confirmation_token": "503593fa7b589d4abfb6bfc376a80a3738c431e8d01e8ef2eb5a431437efaeed"
  },
  "cascade": false
}
```

Building it from a saved preview:

```sh
python3 -c 'import json,sys; json.dump({"preview": json.load(open("preview.json")), "cascade": False}, sys.stdout)' \
  | backcraft call resource_hard_delete --request -
```

```text
{"resource":{"kind":"schedule",...},"deleted_db_rows":2,"deleted_files":0,"deleted_file_bytes":0,
 "retained_shared_raw_objects":0,"vacuumed":true}
```

## Notes

- Report `deleted_db_rows`, `deleted_files`, `deleted_file_bytes`. `vacuumed` means a checkpoint, not a
  smaller file; run `storage_maintenance` `compact` separately if needed.
- A queued or running job is never deleted, even with cascade.
- Never resend after a lost reply: the delete may have happened. Check with the resource's read tool and
  do not estimate the lost counts.
- If approval and execution are far apart, take the preview right before executing.

## Errors

- `CONFLICT: live references block this delete; pass cascade after reviewing the preview`
- `CONFLICT: delete confirmation token does not match the preview`: the preview was edited.
- `CONFLICT: delete scope changed since the preview; request a new preview`: preview again and get the
  new scope approved.
- `CONFLICT: delete preview confirmation expired; request a new preview`: extending `expires_at` is a
  token mismatch. Preview again and check that the scope still matches the approval.
- `INVALID_CONFIG: unknown … ID for deletion`: already deleted.

Schema: [`schema/tools/resource_hard_delete.json`](schema/tools/resource_hard_delete.json).
