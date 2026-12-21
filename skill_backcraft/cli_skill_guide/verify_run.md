# verify_run

Submit independent verification of a catalogued export artifact, optionally with deterministic replay.

Side effect: write. Creates a job.

## Example

```json
{"request_id": "verify-001", "artifact_id": "artifact-example", "replay": true}
```

## Notes

- `artifact_id` comes from [`artifact_query`](artifact_query.md) `list`.
- The reply is a job; its terminal output kind is `VALIDATION`. Read it with
  [`job_control`](job_control.md) `get` and report a failure's findings as they are.
- `replay:false` checks the package; `replay:true` also re-runs it deterministically and compares.

Schema: [`schema/tools/verify_run.json`](schema/tools/verify_run.json).
