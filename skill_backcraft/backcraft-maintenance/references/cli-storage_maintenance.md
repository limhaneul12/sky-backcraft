# `storage_maintenance` — CLI usage

`storage_maintenance` inspects data-root storage (`usage`, `growth`, `health_diagnostics`,
`list_backups`, `retention_candidates`: read) and runs maintenance (`create_backup`, `checkpoint`,
`compact`: local storage change; `hard_delete_batch`: irreversible delete). It accepts no filesystem path.
Make delete previews with `resource_delete_preview` (`cli-resource_delete_preview.md`); execute a single one with
`resource_hard_delete` (`cli-resource_hard_delete.md`). This tool's `hard_delete_batch` executes several
approved previews at once.

Not in the public MCP list. Run it with `backcraft call storage_maintenance --request <file | ->`. Do not
confuse it with the direct-open command `backcraft storage-maintenance --request ...`, used only when no
server owns the root.

## Action summary

| action | fields | writes | content |
|---|---|---|---|
| `usage` | none | no | SQLite, WAL, raw, sealed ledger, export, backup bytes and limits |
| `growth` | optional `earlier` (previous `sample`) | no | current exact byte sample; with `earlier`, a growth comparison. Not stored on the server |
| `health_diagnostics` | none | no | pages/freelist, per-table/index allocation, WAL frame lag, sealed-ledger reclaim headroom |
| `create_backup` | `request_id` | yes | server-managed backup. Max 8, 16 GiB total |
| `list_backups` | none | no | backup receipt list |
| `retention_candidates` | `cutoff`, `keep_recent`, `offset`, `limit` (1~100) | no | cleanup candidates with each candidate's delete preview |
| `checkpoint` | `mode`: `PASSIVE`/`RESTART`/`TRUNCATE` | yes | merges WAL into the main DB. No row delete, no file rewrite |
| `compact` | none | yes | checkpoint → VACUUM → checkpoint → integrity check |
| `hard_delete_batch` | `requests:[{preview, cascade}]` (1~8) | delete | sequential per preview, stops at the first failure |

Default limits: SQLite 8 GiB (`sqlite.limit_bytes`), whole data root 16 GiB.

## Example 1. `usage`

```sh
echo '{"action":"usage"}' | backcraft call storage_maintenance --request -
```

Actual response (abridged):

```json
{"result":"usage","usage":{
  "sqlite":{"allocated_bytes":15220736,"live_bytes":7315456,"reusable_bytes":7905280,"wal_bytes":6060552,
            "effective_db_bytes":21281288,"limit_bytes":8589934592,
            "main_db_utilization":{"value":0.0017719268798828125,"null_reason":null},
            "effective_utilization":{"value":0.002477467991411686,"null_reason":null}},
  "raw_bytes":102062,"sealed_ledger_bytes":609893,"exports_bytes":0,
  "managed_backup_count":0,"managed_backup_limit_count":8,"managed_backup_limit_bytes":17179869184,
  "data_root_utilization":{"value":0.0025603504618629813,"null_reason":null},"total_managed_bytes":21993243}}
```

`effective_db_bytes = allocated_bytes + wal_bytes`. `reusable_bytes` is reused by the next writes but is
not removed from the limit calculation. Do not judge headroom from `live_bytes` alone.

## Example 2. `growth` — comparing two samples

The first call `{"action":"growth"}` responds `{"result":"growth","observation":{"sample":{...}}}`.
Put `observation.sample` unchanged into `earlier`:

```json
{
  "action": "growth",
  "earlier": {
    "database_scope_digest": "91850d480abe6b8a7a2e1d797b61ef049b277629d1117e325d72f5dda6ce1ae4",
    "observed_at_utc": "2026-12-09T03:31:35.192452Z",
    "usage": {
      "exports_bytes": 0, "managed_backup_bytes": 0, "raw_bytes": 102062, "sealed_ledger_bytes": 609893,
      "sqlite_allocated_bytes": 15220736, "sqlite_effective_bytes": 21281288, "sqlite_live_bytes": 7315456,
      "sqlite_reusable_bytes": 7905280, "sqlite_wal_bytes": 6060552, "total_managed_bytes": 21993243
    }
  }
}
```

Actual response's `observation.comparison`: `{"earlier_observed_at_utc":"2026-12-09T03:31:35.192452Z","elapsed_nanoseconds":6424446000,"sqlite_wal":{"delta_bytes":0,"bytes_per_second":0.0},"total_managed":{"delta_bytes":0,"bytes_per_second":0.0},...}`.
`delta_bytes` is a signed integer (negative = shrink). No `comparison` means first observation, not zero change.
Samples are not stored on the server; the caller keeps them.

## Example 3. `health_diagnostics`

`{"action":"health_diagnostics"}` → `diagnostics` (abridged, actual):
`{"page_size":4096,"total_pages":3716,"freelist_pages":1930,"wal_health":{"wal_bytes":6060552,"total_frames":474,"checkpointed_frames":0,"uncheckpointed_frame_lag":474,"busy":false},"ledger_health":{"runs_detail_count":1,"runs_sealed_count":0,"runs_compacted_count":9,"uncompacted_sealed_runs":0,"reclaimable_detail_rows":0,"reclaimable_estimated_bytes":0,...},"tables":[{"name":"...","row_count":...,"page_count":...,"estimated_bytes":...,"indexes":[...]}, ...]}`.
No checkpoint, VACUUM or schema change.

## Example 4. `create_backup` and `list_backups`

```sh
echo '{"action":"create_backup","request_id":"skill-backup-001"}' | backcraft call storage_maintenance --request -
```

Actual response: `{"result":"backup","receipt":{"id":"backup-0bed381359f955c189e16ba9e94658a1cdfe70c3f1fa81216c311acbf3c4c667","bytes":15937165,"created_at":"2026-12-09T03:31:45.595784Z","manifest_digest":"cd8f6768…","source_identity_digest":"d646114b…","request_id":"skill-backup-001"}}`.
The same `request_id` returns the same receipt. `list_backups` → `{"result":"backups","page":{"items":[...],"returned_count":1,"total_count":1,"next_cursor":null}}`.
Creating a backup is not a client download or a restore verification.

## Example 5. `checkpoint` and `compact`

```sh
echo '{"action":"checkpoint","mode":"TRUNCATE"}' | backcraft call storage_maintenance --request -
echo '{"action":"compact"}' | backcraft call storage_maintenance --request -
```

Actual results: checkpoint `outcome` is `{"mode":"TRUNCATE","busy":false,"log_frames":0,"checkpointed_frames":0,"before":{"wal_bytes":6060552,...},"after":{"wal_bytes":0,...}}`.
compact `outcome` is `{"integrity":"ok","reclaimed_bytes":7577600,"before":{"allocated_bytes":15220736,...},"after":{"allocated_bytes":7643136,"reusable_bytes":0,...}}`.
Report `busy:true` or `SQLITE_BUSY` as is and do not repeat rapidly. Do not compact after every
delete. It may be rejected while compute or collection is running. Do not cancel work on your own.

## Example 6. `retention_candidates`

```json
{"action":"retention_candidates","cutoff":"2026-12-10T00:00:00Z","keep_recent":1,"offset":0,"limit":2}
```

`list_backups` answers one page: `page.next_cursor` is always `null` and it takes no paging input. Each `page.items[]` is `{created_at, resource:{kind:"job",job_id:...}, preview:{...}}`, and
`preview` has the same shape as `resource_delete_preview` (`cascade_required`, `blockers`, `cascade`,
`retained_shared`, `confirmation_token`, `expires_at`, etc.). A collection-job candidate's preview showed the
datasets and runs that job made as `live_reference`, and lineage a research suite retains as `protected_reference`
(`"a research suite retains this frozen lineage; preview-delete the suite first"`).
A candidate appearing is not delete approval.

## Example 7. `hard_delete_batch`

If the approved full preview responses (`resource_delete_preview` output) are saved as `p1.json` and `p2.json`:

```sh
python3 -c 'import json,sys; json.dump({"action":"hard_delete_batch","requests":[{"preview":json.load(open("p1.json")),"cascade":False},{"preview":json.load(open("p2.json")),"cascade":False}]}, sys.stdout)' \
  | backcraft call storage_maintenance --request -
```

Actual response: `{"result":"hard_delete_batch","outcomes":[{"resource":{"kind":"policy","policy_id":"policy-716a4828…"},"deleted_db_rows":3,"deleted_files":0,"deleted_file_bytes":0,"retained_shared_raw_objects":0,"vacuumed":true},{"resource":{"kind":"policy","policy_id":"policy-2529a67e…"},"deleted_db_rows":2,...}]}`.
The batch runs sequentially and stops at a failure; it is not an atomic transaction that undoes earlier deletes. `vacuumed`
means checkpoint, not file shrink. Do not put previews with overlapping scopes in one batch.

## Common errors

- `unknown variant \`FULL\`, expected one of \`PASSIVE\`, \`RESTART\`, \`TRUNCATE\`` (`code -32602`).
- `INVALID_CONFIG: hard-delete batch requires 1..=8 previewed requests`.
- Preview errors inside a batch are the same as single `resource_hard_delete` (`cli-resource_hard_delete.md`).
- When another write tool rejects with `STORAGE_PRESSURE`, the hint is
  `Run explicit \`storage_maintenance\` (WAL checkpoint or bounded cleanup; \`backcraft call storage_maintenance\` on the server's machine or from the desktop app) to relieve storage pressure before submitting further writes`
  and the message's remedy is `remedy=run storage_maintenance action=checkpoint mode=TRUNCATE (backcraft call storage_maintenance on the server's machine or from the desktop app)`
  or `remedy=storage_maintenance action=compact or explicit hard-delete of finished resources (backcraft call storage_maintenance / resource_delete_preview on the server's machine or from the desktop app)`.
  Follow the remedy (wording taken from source; storage pressure was not reproduced while writing this document).

## When you need more schema

`backcraft tool-schema storage_maintenance --action <name>`: read/maintenance actions 0.6~0.9 KB each
(`growth` 2,628), `hard_delete_batch` 7,137, whole 12,397 bytes.

## Safety rules

- If asked only to inspect, stop at inspection and proposals.
- Use `hard_delete_batch` only for the exact preview scope the user approved. Do not create automatic scheduled deletion.
- Do not resend a batch whose response was lost. Check each resource's survival with its read tool.
