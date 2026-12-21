# policy_delete_query

Read one policy-deletion request by its durable `request_id` without resuming any work: the request
state and each item's status.

Side effect: read.

## Example

```json
{"request_id": "policy-delete-001"}
```

## Notes

- Request states: `PENDING`, `COMPLETE`, `PARTIAL`, `INTERRUPTED`. Item statuses: `PENDING`, `DELETED`,
  `BLOCKED`, `STALE`, `FAILED`, `INTERRUPTED_NOT_APPLIED`, with reason codes such as `BUILTIN_POLICY`,
  `REFERENCED_PAPER`, `REFERENCED_AUTOMATION`, `ACTIVE_JOB`, `PREVIEW_EXPIRED`, `SCOPE_CHANGED`.
- Use it after a lost [`policy_delete_write`](policy_delete_write.md) reply instead of resending.

Schema: [`schema/tools/policy_delete_query.json`](schema/tools/policy_delete_query.json).
