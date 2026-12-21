# policy_query

List policies, read one exact revision, page a policy's revision history, or list the runs that used a
revision.

Side effect: read.

## Actions

| action | Fields | Purpose |
|---|---|---|
| `list` | `limit`, `cursor` | policies |
| `get` | `reference` | one exact revision with its full definition |
| `history` | `policy_id`, `limit`, `cursor` | the policy's revisions |
| `runs` | `reference`, `limit`, `cursor` | runs that used the revision |

`reference` is `{policy_id, revision_id, definition_digest}`, exactly as `policy_write` returned it.

## Example

```json
{"action": "list"}
```

## Notes

- Copy references verbatim. A wrong `definition_digest` fails later as `INPUT_HASH_MISMATCH`.
- Before `policy_write` `revise`, read the head with `get` and pass its `revision_id` as
  `expected_parent_revision_id`.
- Older paging names (`after_policy_id`, `before_revision_number`) still work but not with `cursor`.

Schema: [`schema/tools/policy_query.json`](schema/tools/policy_query.json).
