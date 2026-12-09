# `resource_delete_preview` — CLI 사용법

`resource_delete_preview`는 등록된 자원 하나를 하드 삭제할 때의 정확한 범위를 계산해 보여 준다
(읽기 전용, 아무것도 지우지 않는다). 응답에는 함께 지워질 의존 자원(`cascade`), 삭제를 막는 참조
(`blockers`), 공유되어 남는 자원(`retained_shared`), 회수할 파일 바이트, 600초 뒤 만료되는
`confirmation_token`이 들어 있다. 이 응답 **전체**가 다음 단계 `resource_hard_delete`
(`cli-resource_hard_delete.md`) 또는 `storage_maintenance`의 `hard_delete_batch` 입력이 된다.
삭제 후보 탐색은 MCP `history_query`·`dataset_query`·`policy_query`와 `storage_maintenance`의
`retention_candidates`로 한다.

공개 MCP 목록에는 없다. `spot-lab call resource_delete_preview --request <파일 | ->`로 실행한다.

## 요청 형태(`kind`로 구분)

action이 아니라 `kind` 태그를 쓴다. 그래서 `spot-lab tool-schema resource_delete_preview --action ...`은
`INVALID_CONFIG: tool resource_delete_preview has no action variants`로 실패한다. `--action` 없이 쓴다.

| `kind` | ID 필드 |
|---|---|
| `policy` | `policy_id` |
| `dataset` | `dataset_id` |
| `job` | `job_id` |
| `run` | `run_id` |
| `evidence_snapshot` | `snapshot_id` |
| `artifact` | `artifact_id` |
| `suite` | `suite_id` |
| `schedule` | `schedule_id` |
| `backup` | `backup_id` |
| `paper_session` | `session_id` |

응답 필드: `resource`, `scope_digest`, `cascade_required`, `blockers[]`(`class`: `active_job` /
`live_reference` / `protected_reference`, `reason`, `reference`), `cascade[]`(`kind`, `count`, 최대 20개의
`examples`), `retained_shared[]`, `db_row_estimate`, `exclusive_file_count`, `reclaimable_file_bytes`,
`irreversible`(항상 `true`), `expires_at`, `confirmation_token`.

- `live_reference`: `cascade:true`로 함께 지울 수 있다(예: run을 만든 job 이력).
- `active_job`, `protected_reference`: cascade로도 지울 수 없다. 대기·실행 중 job은 끝날 때까지, research
  suite가 보존하는 계보는 suite를 먼저 지울 때까지 막힌다.

## 예제 1. 막힌 스케줄 — cascade 불필요

```sh
echo '{"kind":"schedule","schedule_id":"schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"}' \
  | spot-lab call resource_delete_preview --request - > preview.json
```

실제 응답:

```json
{"resource":{"kind":"schedule","schedule_id":"schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"},
 "blockers":[],"cascade":[{"count":1,"examples":["schedule-85c2e500…"],"kind":"schedule"}],
 "cascade_required":false,"db_row_estimate":2,"exclusive_file_count":0,"reclaimable_file_bytes":0,
 "retained_shared":[{"count":1,"kind":"job"},{"count":1,"kind":"attempt"}],
 "irreversible":true,"expires_at":"2026-12-09T03:42:29.342378Z",
 "scope_digest":"7783f3e71636372be437aa5d47f21235fabc13fa442fabb51fa9f4461d24473e",
 "confirmation_token":"503593fa7b589d4abfb6bfc376a80a3738c431e8d01e8ef2eb5a431437efaeed"}
```

## 예제 2. run — cascade 필요

`{"kind":"run","run_id":"run-607d156c80d9738b2d4cc80c252d33a63d6f904bbbda89c31231278d0efb41cf"}`의 실제 응답(요약):
`"cascade_required":true`, `blockers:[{"class":"live_reference","reason":"the producing job attempt records this run as its output; cascade removes the job history","reference":"job-c2130267…"}]`,
`cascade`: job 1, attempt 1, run 1, artifact 1. `retained_shared`: plan 1, policy 2. `reclaimable_file_bytes` 235993.
run 삭제는 그 run을 만든 job·attempt 이력도 지운다. 계획과 정책은 남는다.

## 예제 3. 정책 — 큰 cascade

참조가 많은 정책(`{"kind":"policy","policy_id":"policy-350dc162…"}`)의 실제 `cascade`: policy 1,
policy_revision 1, plan 11, job 9, attempt 9, run 9, artifact 9(`db_row_estimate` 132). 정책 삭제는 그 정책을 쓴
계획과 run까지 지운다. 이 목록을 숨기지 않고 사용자에게 그대로 보여 준다.

다음 단계(모든 예제 공통): `cascade`와 `blockers`를 사용자에게 보여 주고 그 정확한 범위에 대한 승인을
받는다. 승인을 받으면 600초 안에 `resource_hard_delete`로 응답 전체를 보낸다. 지나면 다시 preview한다.

## 자주 나는 오류

- `INVALID_CONFIG: unknown schedule ID for deletion: schedule-…`: 이미 지워졌거나 없는 ID다.
- `INVALID_CONFIG: PolicyId must contain 1..96 ASCII letters, digits, hyphens or underscores` (`code -32602`):
  ID 형식이 틀렸다(예: 공백이 섞인 값).

## 스키마가 더 필요할 때

`spot-lab tool-schema resource_delete_preview` (4,392 bytes, `--action` 불가).

## 안전 수칙

- preview는 삭제 승인이 아니다. 후보를 보여 준 것만으로 지우지 않는다.
- 정책 전용 인벤토리·감사·확인 문구가 필요한 정책 삭제는 MCP `policy_delete_query`/`policy_delete_write`
  경로도 있다(활성 paper·LIVE 세션이 참조하는 정책은 막힌다).
- 삭제한 내장 정책(S1~S5 등)은 자동 복원되지 않는다. 운영자의 `spot-lab reseed-policies`가 필요하다.
