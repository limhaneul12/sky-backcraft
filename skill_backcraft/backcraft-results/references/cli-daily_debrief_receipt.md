# `daily_debrief_receipt` — CLI usage

`daily_debrief_receipt` verifies an Alexandria readback receipt against the server's persisted
KST daily settlement (`automation_session_query(action="daily_settlement")`) or single-session
daily debrief, then imports it idempotently through the sole database owner.

Not on the public or remote OAuth MCP list (`lab_status.cli_only_tools`). Run it on the server
host with `backcraft call daily_debrief_receipt --request <file | ->` (or
`backcraft daily-debrief-receipt --request <file> [--data-root <dir>]`, which automatically routes
through `.cli-endpoint.json` whenever a running server owns the data root and falls back to direct
verified SQLite import only when offline).

## Required workflow

1. Read the persisted account-level KST settlement via MCP (with `trading:read` or Desktop):
   `automation_session_query({action:"daily_settlement", account_identity, mode, kst_date})`
   and obtain `source_digest`, `source_digest_version` (`ACCOUNT_COMPOSITE_V1`), and every
   session's `{session_id, source_digest, source_digest_version}` from `sessions[]`.
2. Write the daily debrief note to Alexandria, then **read back** the actual stored bytes and
   metadata from Alexandria to obtain `note_id`, `note_content_hash`, and the independent provider
   verification flags (`canonical_identity_resolved`, `source_readable`, `indexed`,
   `duplicate_safe`, `vector_indexed`, `graph_linked`, `temporal_linked`). Leave any unprovided
   flag as `null` — never turn `null` into `false` or infer one flag from another.
3. Submit the receipt through the server owner:

```json
{
  "mode": "LIVE",
  "account_identity": "live:upbit:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "kst_date": "2026-10-14",
  "logical_key": "backcraft/daily-debrief/live:upbit:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef/2026-10-14",
  "source_digest": "<settlement.source_digest>",
  "source_digest_version": "ACCOUNT_COMPOSITE_V1",
  "session_digests": [
    {
      "session_id": "auto-btc-session",
      "source_digest": "<sessions[0].source_digest>",
      "source_digest_version": "V31_RECEIPT_SEQUENCE"
    },
    {
      "session_id": "auto-eth-session",
      "source_digest": "<sessions[1].source_digest>",
      "source_digest_version": "V31_RECEIPT_SEQUENCE"
    }
  ],
  "supersedes_source_digest": null,
  "note_id": "alexandria-note-2026-10-14",
  "note_content_hash": "<sha256-of-readback-bytes>",
  "canonical_identity_resolved": true,
  "source_readable": true,
  "indexed": true,
  "duplicate_safe": true,
  "vector_indexed": null,
  "graph_linked": null,
  "temporal_linked": null,
  "provider_verified_at_utc": "2026-10-14T15:05:00Z",
  "observed_at_utc": "2026-10-14T15:05:01Z"
}
```

```sh
backcraft call daily_debrief_receipt --request receipt.json
```

## Response and fail-closed guarantees

- Response JSON (`DebriefReceiptImportResult`):
  `{"stored": true, "logical_key": "...", "source_digest": "...", "source_digest_version": "ACCOUNT_COMPOSITE_V1", "session_count": 2}`.
- **Idempotency**: re-submitting the identical receipt returns `"stored": false` without creating
  a duplicate record.
- **No partial-session masking**: `session_digests` must be sorted in ascending `session_id` order
  with no duplicates and must bind every session present for `(mode, account_identity, kst_date)`.
  A receipt covering only a subset of sessions is rejected fail-closed so one session's receipt
  never hides another session.
- **Late-fill amendments**: when a late-arriving fill updates a past KST day's settlement digest,
  re-query `daily_settlement`, publish an amended Alexandria revision, and set
  `supersedes_source_digest` to the prior verified `source_digest` (it must differ from the new
  `source_digest`). The original receipt remains preserved.
- **Migration `0031` digest version boundary**: migration `0031` persisted fill `receipt_sequence`,
  which changes post-0031 fill-day digests (`V31_RECEIPT_SEQUENCE` / `BOUNDED_V1` /
  `ACCOUNT_COMPOSITE_V1`) relative to legacy `PRE_V31_FILL_ORDER` receipts. Historical pre-0031
  receipts are never rewritten or overwritten; when a saved receipt matches only the pre-0031
  digest, dashboards and settlements fail closed with
  `ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY`.
- **Never** include trading tokens, Upbit API keys, or owner approval codes in receipt requests or
  handoff artifacts.
