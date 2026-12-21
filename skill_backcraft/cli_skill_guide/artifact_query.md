# artifact_query

Receive exported files: list a run's artifacts, then read each file in pinned-hash hex chunks.

Side effect: read.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `list` | `run_id` | artifact metadata: `artifact_id`, `file_name`, `media_type`, `bytes`, `complete`, `retrieval.read_arguments` |
| `read` | `artifact_id`, `expected_sha256`, `offset`, `limit` | one chunk: `data_hex`, `raw_bytes`, `chunk_sha256`, `next_offset` |

## Example

```json
{"action": "list", "run_id": "run-607d156c80d9738b2d4cc80c252d33a63d6f904bbbda89c31231278d0efb41cf"}
```

## Notes

- Start each file with its `retrieval.read_arguments` from `list`, then repeat `read` with
  `offset = next_offset` until `next_offset` is `null`. `limit` is 1..131072 bytes.
- Decode `data_hex`, concatenate the chunks in order and check the full SHA-256 against
  `expected_sha256` before using the file.
- Artifacts exist after [`export_report`](export_report.md) completes.

Schema: [`schema/tools/artifact_query.json`](schema/tools/artifact_query.json).
