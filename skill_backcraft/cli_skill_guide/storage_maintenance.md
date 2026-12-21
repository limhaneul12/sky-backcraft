# storage_maintenance

Inspect data-root storage and run explicit maintenance. Accepts no filesystem path.

Side effect: destructive, as `backcraft tools` marks the tool. `usage`, `growth`, `health_diagnostics`,
`list_backups` and `retention_candidates` only read; `create_backup`, `checkpoint` and `compact`
change local storage; `hard_delete_batch` deletes irreversibly.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `usage` | none | SQLite, WAL, raw, sealed-ledger, export and backup bytes against the limits |
| `growth` | optional `earlier` | a fresh exact-byte `sample`; with `earlier` (a previous `observation.sample`, unchanged) also a `comparison` |
| `health_diagnostics` | none | pages and freelist, per-table and index allocation, WAL frame lag, sealed-ledger reclaim headroom |
| `create_backup` | `request_id` | a server-managed backup; at most 8 and 16 GiB in total |
| `list_backups` | none | backup receipts, one page |
| `retention_candidates` | `cutoff`, `keep_recent`, `limit` (1..100), `cursor` | cleanup candidates, each with its delete preview |
| `checkpoint` | `mode`: `PASSIVE`, `RESTART`, `TRUNCATE` | fold the WAL into the main database; deletes no rows |
| `compact` | none | checkpoint, `VACUUM`, checkpoint, integrity check |
| `hard_delete_batch` | `requests:[{preview, cascade}]`, 1..8 | execute approved previews in order, stopping at the first failure |

Default limits: SQLite 8 GiB, whole data root 16 GiB.

## Example

```json
{"action": "usage"}
```

```text
{"result":"usage","usage":{"sqlite":{"allocated_bytes":15220736,"live_bytes":7315456,"reusable_bytes":7905280,
 "wal_bytes":6060552,"effective_db_bytes":21281288,"limit_bytes":8589934592,...},"raw_bytes":102062,
 "sealed_ledger_bytes":609893,"exports_bytes":0,"managed_backup_count":0,"total_managed_bytes":21993243,...}}
```

## Notes

- `effective_db_bytes = allocated_bytes + wal_bytes`. `reusable_bytes` is reused by later writes but
  still counts against the limit; do not judge headroom from `live_bytes`.
- `growth`: the server stores no samples; keep them yourself. `delta_bytes` is signed. No `comparison`
  means a first observation, not zero growth.
- `create_backup` with the same `request_id` returns the same receipt. A backup is neither a download
  nor a verified restore.
- `checkpoint`/`compact` report `busy`; report `busy:true` or `SQLITE_BUSY` as is and do not retry in a
  loop. Do not compact after every delete. It may be refused while a job runs; do not cancel work to
  make room.
- `retention_candidates` items are `{created_at, resource, preview}`; `preview` has the
  `resource_delete_preview` shape. A candidate is not delete approval.
- `hard_delete_batch` is not atomic: earlier deletes stay when a later one fails. `vacuumed` in an
  outcome means a checkpoint, not a smaller file. Do not batch previews with overlapping scopes, and do
  not resend a batch after a lost reply; check each resource with its read tool.
- When a write is refused with `STORAGE_PRESSURE`, follow the `remedy` in the message: `checkpoint` with
  `mode:"TRUNCATE"`, or `compact`, or a previewed hard delete of finished resources.
- The native `backcraft storage-maintenance` works only when no server owns the root.

## Errors

- `unknown variant FULL, expected one of PASSIVE, RESTART, TRUNCATE` (`-32602`)
- `INVALID_CONFIG: hard-delete batch requires 1..=8 previewed requests`
- Preview errors inside a batch are those of [`resource_hard_delete`](resource_hard_delete.md).

Schema: [`schema/tools/storage_maintenance.json`](schema/tools/storage_maintenance.json),
or `backcraft tool-schema storage_maintenance --action <name>`.
