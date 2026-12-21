# run_backtests

Submit a durable backtest job for a frozen independent-model plan and its exact input digest.

Side effect: write. Creates a job and, when it completes, a run.

## Example

```json
{
  "request_id": "run-eth-h1-001",
  "plan_id": "plan-0e11c9eee9232d15423f2b0379fd96a989c0f43da32679ec125b080aee6b5b5f",
  "input_digest": "41b6a0722c23a200ea65b7906907a37495e1a6cb8c23a083907fc0c5c33dfca7"
}
```

Optional `split_at_utc` is a checkpoint boundary inside one state-preserving run.

## Notes

- `plan_id` and `input_digest` come verbatim from [`plan_backtest`](plan_backtest.md). A different
  digest is `INPUT_HASH_MISMATCH`.
- The reply is a job. Poll [`job_control`](job_control.md) `get`; the terminal output looks like
  `{"state":"COMPLETED","output":{"kind":"RUN","run_id":"run-…","completed_models":2,"blocked_models":0}}`.
  Then read results with [`result_query`](result_query.md).
- Only `INDEPENDENT_MODELS` plans run here. A `SHARED_PORTFOLIO` plan is accepted and its job then fails;
  use [`portfolio_backtest`](portfolio_backtest.md).
- A run over the event limits is refused; the hint points to `preflight_backtest`.

Schema: [`schema/tools/run_backtests.json`](schema/tools/run_backtests.json).
