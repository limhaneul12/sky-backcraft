# `storage_maintenance` — CLI 사용법

`storage_maintenance`는 데이터 루트의 저장 용량을 점검하고(`usage`, `growth`, `health_diagnostics`,
`list_backups`, `retention_candidates`: 읽기) 관리 작업을 실행한다(`create_backup`, `checkpoint`,
`compact`: 로컬 저장소 변경, `hard_delete_batch`: 되돌릴 수 없는 삭제). 파일 시스템 경로는 받지 않는다.
삭제 대상의 preview는 `resource_delete_preview`(`cli-resource_delete_preview.md`)로 만들고, 단건 실행은
`resource_hard_delete`(`cli-resource_hard_delete.md`)로 한다. 이 도구의 `hard_delete_batch`는 승인된
여러 preview를 한 번에 실행한다.

공개 MCP 목록에는 없다. `spot-lab call storage_maintenance --request <파일 | ->`로 실행한다. 서버가
루트를 소유하지 않을 때만 쓰는 직접 열기 명령 `spot-lab storage-maintenance --request ...`와 혼동하지
않는다.

## action 요약

| action | 필드 | 쓰기 | 내용 |
|---|---|---|---|
| `usage` | 없음 | 아니오 | SQLite·WAL·raw·sealed ledger·export·백업 바이트와 한도 |
| `growth` | 선택 `earlier`(이전 `sample`) | 아니오 | 현재 정확한 바이트 샘플, `earlier`가 있으면 증감 비교. 서버에 저장하지 않음 |
| `health_diagnostics` | 없음 | 아니오 | 페이지·freelist, 테이블/인덱스별 할당, WAL frame lag, sealed 원장 회수 여력 |
| `create_backup` | `request_id` | 예 | 서버 관리 백업. 최대 8개, 합계 16 GiB |
| `list_backups` | 없음 | 아니오 | 백업 receipt 목록 |
| `retention_candidates` | `cutoff`, `keep_recent`, `offset`, `limit`(1~100) | 아니오 | 정리 후보와 각 후보의 삭제 preview |
| `checkpoint` | `mode`: `PASSIVE`/`RESTART`/`TRUNCATE` | 예 | WAL을 본 DB로 합친다. 행 삭제·파일 재작성 없음 |
| `compact` | 없음 | 예 | checkpoint → VACUUM → checkpoint → integrity check |
| `hard_delete_batch` | `requests:[{preview, cascade}]`(1~8개) | 삭제 | preview별 순차 실행, 첫 실패에서 중단 |

기본 한도: SQLite 8 GiB(`sqlite.limit_bytes`), 전체 데이터 루트 16 GiB.

## 예제 1. `usage`

```sh
echo '{"action":"usage"}' | spot-lab call storage_maintenance --request -
```

실제 응답(요약):

```json
{"result":"usage","usage":{
  "sqlite":{"allocated_bytes":15220736,"live_bytes":7315456,"reusable_bytes":7905280,"wal_bytes":6060552,
            "effective_db_bytes":21281288,"limit_bytes":8589934592,
            "main_db_utilization":{"value":0.0017719268798828125,"null_reason":null},
            "effective_utilization":{"value":0.002477467991411686,"null_reason":null}},
  "raw_bytes":102062,"sealed_ledger_bytes":609893,"exports_bytes":0,
  "managed_backup_count":0,"managed_backup_limit_count":8,"managed_backup_limit_bytes":17179869184,
  "data_root_utilization":{"value":0.0025603504618629813,"null_reason":null},"total_managed_bytes":21993243}}
```

`effective_db_bytes = allocated_bytes + wal_bytes`다. `reusable_bytes`는 다음 쓰기에 재사용되지만 한도
계산에서 빠지지 않는다. `live_bytes`만 보고 여유가 있다고 판단하지 않는다.

## 예제 2. `growth` — 두 샘플 비교

첫 호출 `{"action":"growth"}`의 응답은 `{"result":"growth","observation":{"sample":{...}}}`다.
`observation.sample`을 그대로 `earlier`에 넣는다:

```json
{
  "action": "growth",
  "earlier": {
    "database_scope_digest": "91850d480abe6b8a7a2e1d797b61ef049b277629d1117e325d72f5dda6ce1ae4",
    "observed_at_utc": "2026-12-09T03:31:35.192452Z",
    "usage": {
      "exports_bytes": 0, "managed_backup_bytes": 0, "raw_bytes": 102062, "sealed_ledger_bytes": 609893,
      "sqlite_allocated_bytes": 15220736, "sqlite_effective_bytes": 21281288, "sqlite_live_bytes": 7315456,
      "sqlite_reusable_bytes": 7905280, "sqlite_wal_bytes": 6060552, "total_managed_bytes": 21993243
    }
  }
}
```

실제 응답의 `observation.comparison`: `{"earlier_observed_at_utc":"2026-12-09T03:31:35.192452Z","elapsed_nanoseconds":6424446000,"sqlite_wal":{"delta_bytes":0,"bytes_per_second":0.0},"total_managed":{"delta_bytes":0,"bytes_per_second":0.0},...}`.
`delta_bytes`는 부호 있는 정수(음수는 축소)다. `comparison`이 없으면 최초 관측이지 0 변화가 아니다.
샘플은 서버에 저장되지 않으므로 호출자가 보관한다.

## 예제 3. `health_diagnostics`

`{"action":"health_diagnostics"}` → `diagnostics`(요약, 실제):
`{"page_size":4096,"total_pages":3716,"freelist_pages":1930,"wal_health":{"wal_bytes":6060552,"total_frames":474,"checkpointed_frames":0,"uncheckpointed_frame_lag":474,"busy":false},"ledger_health":{"runs_detail_count":1,"runs_sealed_count":0,"runs_compacted_count":9,"uncompacted_sealed_runs":0,"reclaimable_detail_rows":0,"reclaimable_estimated_bytes":0,...},"tables":[{"name":"...","row_count":...,"page_count":...,"estimated_bytes":...,"indexes":[...]}, ...]}`.
checkpoint·VACUUM·스키마 변경을 하지 않는다.

## 예제 4. `create_backup`과 `list_backups`

```sh
echo '{"action":"create_backup","request_id":"skill-backup-001"}' | spot-lab call storage_maintenance --request -
```

실제 응답: `{"result":"backup","receipt":{"id":"backup-0bed381359f955c189e16ba9e94658a1cdfe70c3f1fa81216c311acbf3c4c667","bytes":15937165,"created_at":"2026-12-09T03:31:45.595784Z","manifest_digest":"cd8f6768…","source_identity_digest":"d646114b…","request_id":"skill-backup-001"}}`.
같은 `request_id`는 같은 receipt를 돌려준다. `list_backups` → `{"result":"backups","page":{"records":[...],"total_count":1,"next_offset":null}}`.
백업 생성은 클라이언트 다운로드나 복원 검증이 아니다.

## 예제 5. `checkpoint`와 `compact`

```sh
echo '{"action":"checkpoint","mode":"TRUNCATE"}' | spot-lab call storage_maintenance --request -
echo '{"action":"compact"}' | spot-lab call storage_maintenance --request -
```

실제 결과: checkpoint `outcome`은 `{"mode":"TRUNCATE","busy":false,"log_frames":0,"checkpointed_frames":0,"before":{"wal_bytes":6060552,...},"after":{"wal_bytes":0,...}}`.
compact `outcome`은 `{"integrity":"ok","reclaimed_bytes":7577600,"before":{"allocated_bytes":15220736,...},"after":{"allocated_bytes":7643136,"reusable_bytes":0,...}}`.
`busy:true`나 `SQLITE_BUSY`는 그대로 보고하고 빠르게 반복하지 않는다. compact는 삭제할 때마다
하지 않는다. 실행 중인 계산·수집이 있으면 거절될 수 있다. 작업을 임의로 취소하지 않는다.

## 예제 6. `retention_candidates`

```json
{"action":"retention_candidates","cutoff":"2026-12-10T00:00:00Z","keep_recent":1,"offset":0,"limit":2}
```

실제 응답: `page.total_count` 5, `next_offset` 2. 각 `records[]`는 `{created_at, resource:{kind:"job",job_id:...}, preview:{...}}`이며
`preview`는 `resource_delete_preview`와 같은 형식이다(`cascade_required`, `blockers`, `cascade`,
`retained_shared`, `confirmation_token`, `expires_at` 등). 수집 job 후보의 preview에는 그 job이 만든
데이터셋·run이 `live_reference`로, research suite가 보존하는 계보가 `protected_reference`
(`"a research suite retains this frozen lineage; preview-delete the suite first"`)로 나왔다.
후보가 나왔다고 삭제 승인으로 보지 않는다.

## 예제 7. `hard_delete_batch`

승인된 preview 응답 전체(`resource_delete_preview` 출력)를 각각 `p1.json`, `p2.json`에 저장했다면:

```sh
python3 -c 'import json,sys; json.dump({"action":"hard_delete_batch","requests":[{"preview":json.load(open("p1.json")),"cascade":False},{"preview":json.load(open("p2.json")),"cascade":False}]}, sys.stdout)' \
  | spot-lab call storage_maintenance --request -
```

실제 응답: `{"result":"hard_delete_batch","outcomes":[{"resource":{"kind":"policy","policy_id":"policy-716a4828…"},"deleted_db_rows":3,"deleted_files":0,"deleted_file_bytes":0,"retained_shared_raw_objects":0,"vacuumed":true},{"resource":{"kind":"policy","policy_id":"policy-2529a67e…"},"deleted_db_rows":2,...}]}`.
배치는 순차 처리되고 실패에서 멈추며, 앞선 삭제를 되돌리는 원자적 트랜잭션이 아니다. `vacuumed`는
checkpoint 의미이지 파일 축소가 아니다. 범위가 겹치는 preview는 한 배치에 묶지 않는다.

## 자주 나는 오류

- `unknown variant \`FULL\`, expected one of \`PASSIVE\`, \`RESTART\`, \`TRUNCATE\`` (`code -32602`).
- `INVALID_CONFIG: hard-delete batch requires 1..=8 previewed requests`.
- 배치 안의 preview 오류는 단건 `resource_hard_delete`와 같다(`cli-resource_hard_delete.md`).
- 다른 쓰기 도구가 `STORAGE_PRESSURE`로 거절하면 힌트가
  `Run explicit \`storage_maintenance\` (WAL checkpoint or bounded cleanup; \`spot-lab call storage_maintenance\` on the server's machine or from the desktop app) to relieve storage pressure before submitting further writes`
  이고, 메시지의 remedy는 `remedy=run storage_maintenance action=checkpoint mode=TRUNCATE (spot-lab call storage_maintenance on the server's machine or from the desktop app)`
  또는 `remedy=storage_maintenance action=compact or explicit hard-delete of finished resources (spot-lab call storage_maintenance / resource_delete_preview on the server's machine or from the desktop app)`다.
  remedy를 따른다(문구는 소스 기준이며 이 문서 작성 중에 저장 압박을 재현하지는 않았다).

## 스키마가 더 필요할 때

`spot-lab tool-schema storage_maintenance --action <name>`: 조회·관리 action은 각각 0.6~0.9 KB
(`growth` 2,628), `hard_delete_batch` 7,137, 전체 12,397 bytes.

## 안전 수칙

- 점검만 요청받았으면 점검·제안까지만 한다.
- `hard_delete_batch`는 사용자가 승인한 정확한 preview 범위에만 쓴다. 자동 정기 삭제를 만들지 않는다.
- 응답을 잃은 배치를 다시 보내지 않는다. 각 자원의 읽기 도구로 생존 여부를 확인한다.
