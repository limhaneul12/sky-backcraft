# job_control

Get, request cancellation of, or retry one durable job by its id. Collection, backtest, portfolio,
export and verification tools all answer with a job.

Side effect: write (`cancel`, `retry`); `get` only reads.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `get` | `job_id` | the job with its attempts and, when terminal, its output |
| `cancel` | `job_id` | request cancellation of a queued or running job |
| `retry` | `job_id` | start a new attempt of the job |

## Example

```json
{"action": "get", "job_id": "job-c2130267a4f4925505e86fe10bf59aaa92a7ddae67673a85e253639e19a67915"}
```

## Notes

- Attempt states: `QUEUED`, `RUNNING`, `COMPLETED`, `PARTIAL`, `FAILED`, `CANCELLED`, `INTERRUPTED`,
  `BLOCKED`. Output kinds: `DATASET` (collection), `RUN` (backtest), `PORTFOLIO`, `ARTIFACTS` (export),
  `VALIDATION` (verification).
- A successful submission is not completion. Poll `get` every few seconds until the state is terminal.
- Jobs owned by a collection schedule are retried by the scheduler; do not cancel or retry them here.
- The native `backcraft job --request …` waits for the terminal state but needs the server stopped.

Schema: [`schema/tools/job_control.json`](schema/tools/job_control.json).
