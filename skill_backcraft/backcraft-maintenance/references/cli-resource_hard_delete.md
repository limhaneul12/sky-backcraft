# `resource_hard_delete` — CLI 사용법

`resource_hard_delete`는 `resource_delete_preview`(`cli-resource_delete_preview.md`)로 확인하고 사용자가
승인한 범위를 실제로 지운다(파괴적, 되돌릴 수 없음). DB 행과 그 자원만 쓰던 파일이 실제로 삭제된다.
preview가 만료(600초)됐거나 그 사이 범위가 바뀌었으면 거절된다. 대기·실행 중 job은 cascade로도
지울 수 없다. 여러 건은 `storage_maintenance`의 `hard_delete_batch`(1~8건)로 처리한다. 결과의 행·파일
수를 보고하고, 남긴 자원이 MCP `result_query`·`dataset_query` 등으로 여전히 읽히는지 확인한다.

공개 MCP 목록에는 없다. `spot-lab call resource_hard_delete --request <파일 | ->`로 실행한다.

## 요청 형태

`{"preview": <preview 응답 전체>, "cascade": true|false}`. action은 없다.

- `preview`는 받은 그대로 넣는다. 서버가 `scope_digest`·`expires_at`·`cascade_required`로 토큰을 다시
  계산해 대조하므로 이 값이나 `confirmation_token`을 바꾸면 거절된다.
- `cascade`: preview의 `cascade_required`가 `true`면 `true`여야 한다. 사용자가 그 cascade 범위를
  승인했을 때만 `true`로 보낸다.

## 예제 — preview를 파이프로 넘기기

```sh
echo '{"kind":"schedule","schedule_id":"schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"}' \
  | spot-lab call resource_delete_preview --request - > preview.json
# preview.json의 cascade/blockers를 사용자에게 보여 주고 승인을 받은 뒤:
python3 -c 'import json,sys; json.dump({"preview": json.load(open("preview.json")), "cascade": False}, sys.stdout)' \
  | spot-lab call resource_hard_delete --request -
```

실제 응답:

```json
{"resource":{"kind":"schedule","schedule_id":"schedule-85c2e500a931b7eec444ab19375fd5a679ea2ff1f449baaf5011c63470b9ccc6"},
 "deleted_db_rows":2,"deleted_files":0,"deleted_file_bytes":0,"retained_shared_raw_objects":0,"vacuumed":true}
```

cascade가 필요한 run(`cli-resource_delete_preview.md` 예제 2)은 `"cascade": true`로 보내 실제로
`"deleted_db_rows":14,"deleted_files":1,"deleted_file_bytes":235993`이 나왔다.

다음 단계: `deleted_db_rows`/`deleted_files`/`deleted_file_bytes`를 보고한다. `vacuumed`는 checkpoint
의미이며 파일 축소가 아니다. 파일 축소가 필요하면 `storage_maintenance`의 `compact`를 따로 실행한다.

## 자주 나는 오류

- `CONFLICT: live references block this delete; pass cascade after reviewing the preview`:
  `cascade_required:true`인 preview를 `cascade:false`로 보냈다. 범위를 사용자에게 보여 주고 승인 시에만
  `true`로 다시 보낸다.
- `CONFLICT: delete confirmation token does not match the preview`: preview의 `confirmation_token`
  또는 `expires_at`(또는 `scope_digest`/`cascade_required`)을 바꿨다. 받은 preview를 그대로 쓴다.
- `CONFLICT: delete scope changed since the preview; request a new preview`: preview 뒤에 범위가
  바뀌었다(실측: 정책 preview 뒤 새 revision을 만들었을 때). 새 preview를 만들고 바뀐 범위를 다시 승인받는다.
- 만료된 preview: 아래 "만료" 절 참고.
- `INVALID_CONFIG: unknown schedule ID for deletion: …`: 이미 지워진 자원이다. 응답을 잃은 뒤 다시
  보냈다면 삭제가 이미 끝났을 수 있다. 해당 자원의 읽기 도구로 존재 여부를 확인하고, 사라진
  `DeleteOutcome`의 행·파일 수를 추정하지 않는다.
- 오류 힌트의 `minimal_fix_hint`는 `CONFLICT` 공통 문구(`policy_query`, `expected_parent_revision_id`)라
  삭제와 맞지 않는다. 위의 메시지 본문을 기준으로 판단한다.

## 만료

preview는 `expires_at`(발급 후 600초)까지만 유효하다. 백업 preview를 받고 600초가 지난 뒤 그대로
보낸 실제 결과(종료 코드 1):

```json
{"error":"CONFLICT: delete preview confirmation expired; request a new preview",
 "hint":{"error_code":"CONFLICT","retryable":false,"minimal_fix_hint":"..."},"tool":"resource_hard_delete"}
```

`expires_at`을 늘려서 다시 보내면 토큰 불일치로 거절된다. 같은 대상에 새 preview를 받고, 범위
(`cascade`, `blockers`)가 승인 때와 같은지 확인한 뒤 실행한다. 범위가 달라졌으면 다시 승인을 받는다.
승인과 실행 사이가 길어질 것 같으면 preview를 실행 직전에 받는다.

## 스키마가 더 필요할 때

`spot-lab tool-schema resource_hard_delete` (6,318 bytes, action 없음).

## 안전 수칙

- 되돌릴 수 없다. 실제 preview 범위에 대한 사용자 승인이 있을 때만 실행한다.
- 승인된 대상을 새 cascade 범위로 넓히지 않는다. 범위가 바뀌면 다시 묻는다.
- 응답을 잃었을 때 재전송하지 않는다. 각 자원의 읽기 도구로 상태를 확인한다.
- 현재 확인한 바로는 preview의 정보성 필드(예: `db_row_estimate`)는 토큰에 묶여 있지 않아 바뀌어도
  거절되지 않는다. 범위는 서버가 다시 계산하므로 안전에는 영향이 없지만, preview를 편집하지 않는다.
