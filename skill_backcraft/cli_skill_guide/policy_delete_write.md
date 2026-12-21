# policy_delete_write

Delete explicitly confirmed USER policies whose current policy and owned revisions are unreferenced.
Every item is revalidated and durably read back.

Side effect: destructive, irreversible.

## Request

| Field | Content |
|---|---|
| `request_id` | durable request id; read it back with [`policy_delete_query`](policy_delete_query.md) |
| `items` | 1..100 `{policy_id, preview}`; `preview` echoes `scope_digest`, `expires_at` and `confirmation_token` of a [`resource_delete_preview`](resource_delete_preview.md) `{"kind":"policy",…}` reply |
| `confirmation_text` | one item: its `policy_id` or the policy's current name; N > 1 items: exactly `DELETE N POLICIES` |

## Example

```json
{
  "request_id": "policy-delete-001",
  "items": [
    {
      "policy_id": "policy-350dc162a61670696c257558eaf824ed38a41ee114a0057db729aba01408c5b3",
      "preview": {
        "scope_digest": "7783f3e71636372be437aa5d47f21235fabc13fa442fabb51fa9f4461d24473e",
        "expires_at": "2026-12-09T03:42:29.342378Z",
        "confirmation_token": "503593fa7b589d4abfb6bfc376a80a3738c431e8d01e8ef2eb5a431437efaeed"
      }
    }
  ],
  "confirmation_text": "policy-350dc162a61670696c257558eaf824ed38a41ee114a0057db729aba01408c5b3"
}
```

## Notes

- Builtin policies are read-only here (`BUILTIN_POLICY`). Policies referenced by runs, paper sessions or
  LIVE sessions, or by an active job, are blocked.
- Refusals before any work: `INVALID_SELECTION`, `SELECTION_LIMIT`, `DUPLICATE_POLICY_ID`,
  `CONFIRMATION_MISMATCH`, `REQUEST_ID_CONFLICT`. A missing, expired or changed preview is
  reported per item (`PREVIEW_MISSING`, `PREVIEW_EXPIRED`, `SCOPE_CHANGED`, `TOKEN_MISMATCH`) with the
  remedy `FRESH_PREVIEW_REQUIRED`.
- Show the preview scope to the user first. After a lost reply, read the request with
  `policy_delete_query`; do not resend under a new id.

Schema: [`schema/tools/policy_delete_write.json`](schema/tools/policy_delete_write.json).
