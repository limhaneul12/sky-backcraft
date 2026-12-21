# daily_debrief_receipt

Verify an Alexandria daily-debrief readback receipt against the server's persisted KST daily settlement
(or single-session daily debrief) and its session digests, then import it idempotently through the
server that owns the database.

Side effect: write.

## Workflow

1. Read the persisted account settlement with the MCP tool `automation_session_query`
   `{action:"daily_settlement", account_identity, mode, kst_date}` (trading-read grant or desktop).
   Take `source_digest`, `source_digest_version` (`ACCOUNT_COMPOSITE_V1`) and every session's
   `{session_id, source_digest, source_digest_version}` from `sessions[]`.
2. Write the debrief note to Alexandria, then read back the stored bytes and metadata for `note_id`,
   `note_content_hash` and the provider's own verification flags. Leave a flag the provider did not
   report as `null`; never turn `null` into `false` or infer one flag from another.
3. Submit the receipt.

## Example

```json
{
  "mode": "LIVE",
  "account_identity": "live:upbit:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
  "kst_date": "2026-10-14",
  "logical_key": "backcraft/daily-debrief/live:upbit:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef/2026-10-14",
  "source_digest": "<settlement.source_digest>",
  "source_digest_version": "ACCOUNT_COMPOSITE_V1",
  "session_digests": [
    {"session_id": "auto-btc-session", "source_digest": "<sessions[0].source_digest>", "source_digest_version": "V31_RECEIPT_SEQUENCE"},
    {"session_id": "auto-eth-session", "source_digest": "<sessions[1].source_digest>", "source_digest_version": "V31_RECEIPT_SEQUENCE"}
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

Reply: `{"stored": true, "logical_key": "…", "source_digest": "…", "source_digest_version":
"ACCOUNT_COMPOSITE_V1", "session_count": 2}`.

## Notes

- Idempotent: the identical receipt again returns `"stored": false` and creates nothing.
- `session_digests` must be sorted by `session_id`, without duplicates, and cover every session of
  `(mode, account_identity, kst_date)`. A receipt for a subset is refused, so one session's receipt
  never hides another.
- Late fills: when a late fill changes a past day's settlement digest, re-read `daily_settlement`,
  publish an amended Alexandria revision and set `supersedes_source_digest` to the prior verified
  digest (it must differ from the new one). The original receipt is kept.
- Migration `0031` changed fill-day digests (`V31_RECEIPT_SEQUENCE`, `BOUNDED_V1`,
  `ACCOUNT_COMPOSITE_V1`) relative to legacy `PRE_V31_FILL_ORDER` receipts. Old receipts are never
  rewritten; a receipt that matches only the pre-0031 digest fails closed with
  `ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY`.
- The native `backcraft daily-debrief-receipt --request <file> [--data-root <dir>]` goes through the
  running server when the data root has `.cli-endpoint.json` and opens storage directly only when no
  server runs.
- Never put trading tokens, Upbit keys or owner approval codes in a receipt.

Schema: [`schema/tools/daily_debrief_receipt.json`](schema/tools/daily_debrief_receipt.json).
