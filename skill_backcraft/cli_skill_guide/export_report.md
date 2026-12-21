# export_report

Submit creation of an immutable report package for a run, complete or for one market.

Side effect: write. Creates a job and, when it completes, catalogued artifacts.

## Example

```json
{"request_id": "export-run-001", "run_id": "run-607d156c80d9738b2d4cc80c252d33a63d6f904bbbda89c31231278d0efb41cf"}
```

Add `"market": "KRW-ETH"` for a one-market package.

## Notes

- The reply is a job. Poll [`job_control`](job_control.md) `get` until its output kind is `ARTIFACTS`,
  then list and download the files with [`artifact_query`](artifact_query.md).
- Verify a package with [`verify_run`](verify_run.md), or offline with `backcraft verify-export` /
  `replay-export --directory <dir>` on a downloaded copy.

Schema: [`schema/tools/export_report.json`](schema/tools/export_report.json).
