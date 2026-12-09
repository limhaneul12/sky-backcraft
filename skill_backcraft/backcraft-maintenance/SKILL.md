---
name: backcraft-maintenance
description: Sky Backcraft의 DB·WAL·파일 용량을 점검하고 요청된 백업·checkpoint·compact 또는 preview 범위가 승인된 단건·일괄 삭제를 수행한다. 저장 공간·RESOURCE_LIMIT·리소스 정리에 사용한다. 데이터 수집·실험 실행과 자동 정기 삭제는 시작하지 않는다.
---

# Backcraft 저장 점검·리소스 삭제

점검만 요청받았으면 점검·제안까지 수행한다. 백업·checkpoint·compact는 요청 범위에서
실행하며, 삭제는 **되돌릴 수 없는 하드 삭제**다. 실제 preview 범위에 대한 사용자
승인이 있을 때만 단건 또는 일괄 삭제한다. 이미 같은 범위를 명시적으로 승인했다면
재확인하지 않는다. 승인된 대상을 새 cascade 범위로 확대하지 않는다.

## 접속과 저장 상태 확인

- 실제 action/schema를 확인하고 `lab_status`와 `storage_maintenance(action="usage")`를 읽는다. 이 스킬의 세 도구는 `lab_status.cli_only_tools`에 있으면 아래 "CLI로 실행하는 도구"를 따른다. 도구 요약에 오래된 설명이 있어도 현재 typed action이 기준이다. `sqlite`에는
  `allocated/live/reusable/wal/limit_bytes`(기본 SQLite 한도 `8 GiB`, 전체 data root `16 GiB`)가 구분되어 있다.
- `reusable_bytes`는 다음 쓰기에 재사용되지만 admission 용량에서 사라지는 것은 아니다. usage의 `main_db_utilization`, `effective_db_bytes=allocated_bytes+wal_bytes`, `effective_utilization`과 raw/sealed ledger/exports/backup/전체 data root 한도를 함께 본다. `live_bytes`만 작다고 쓰기를 허용할 수 있다고 판단하지 않는다.
- 증감 추세가 필요하면 `storage_maintenance({action:"growth", earlier?})`를 사용한다. 서버에 샘플을 저장하거나 SQLite/WAL 상태를 바꾸지 않고 현재 정확한 정수 바이트(`sample`: `observed_at_utc`, `database_scope_digest`, `usage`)를 반환한다. 호출자가 보관한 같은 `database_scope_digest`의 이전 `sample`을 `earlier`로 넣으면 `comparison`(`elapsed_nanoseconds`, 부호 있는 `delta_bytes`(음수는 축소), `bytes_per_second`)을 반환하며, `comparison` 부재는 최초 관측이지 0바이트 변화와 다르다.
- 비파괴 물리 진단이 필요하면 `storage_maintenance({action:"health_diagnostics"})`를 사용한다. checkpoint·VACUUM·truncate·스키마 변경 없이 `page_size`/`total_pages`/`freelist_pages`, 테이블·인덱스별 할당량(`tables`), `PRAGMA wal_checkpoint(NOOP)` 기반 `wal_health`(`wal_bytes`/`total_frames`/`checkpointed_frames`/`uncheckpointed_frame_lag`/`busy`), sealed 원장 회수 여력(`ledger_health`: `runs_detail_count`/`runs_sealed_count`/`runs_compacted_count`/`uncompacted_sealed_runs`/`reclaimable_detail_rows`/`reclaimable_estimated_bytes`)을 읽는다. 서버가 루트를 소유하면 `spot-lab call storage_maintenance`로 부르고, 서버가 루트를 소유하지 않을 때만 루트를 직접 여는 `spot-lab storage-maintenance`로도 조회할 수 있다.
- 같은 데이터 루트를 실행 중인 서버가 소유하면 그 서버에 요청을 보내는 `spot-lab call`/`tools`/`tool-schema` 또는 MCP를 사용한다. 루트를 직접 여는 `spot-lab storage-maintenance`, `backup`, `restore` 등은 실행하지 않고 SQLite/raw 파일을 직접 수정·삭제하지 않는다.
- 어느 경로든 `RESOURCE_LIMIT` 실패가 오면 응답에 limit 이름·허용량·사용량·단계·
  조치(remedy)가 포함되어 있다(RESOURCE_LIMIT와 INVALID_CONFIG는 원문이 전달된다).
  remedy를 그대로 따른다. remedy 없이 재시도를 반복하지 않는다.

## CLI로 실행하는 도구

- `storage_maintenance`, `resource_delete_preview`, `resource_hard_delete`는 공개 MCP 목록에 없다(`lab_status.cli_only_tools`). 서버가 있는 컴퓨터의 셸에서 `spot-lab` CLI로 실행한다. `cli_only_tools`가 비어 있는 연결에서는 MCP로 바로 부른다. `history_query`, `dataset_query`, `policy_query`, `job_control` 같은 조회 도구는 MCP로 부르고, 같은 이름으로 `spot-lab call`에도 쓸 수 있다. `lab_status.deletion.reachable_via`가 삭제 도구 경로를 알려 준다(`mcp`, `spot-lab call`, 공개 무인증 연결이면 `none`).
- `spot-lab tools`: 도구마다 이름, `read`/`write`/`destructive`, 요약을 한 줄씩 출력한다.
- `spot-lab tool-schema <tool> [--action <name>]`: 입력 JSON Schema 한 줄. `resource_delete_preview`는 action이 아니라 `kind`로 구분되므로 `--action` 없이 쓴다.
- `spot-lab call <tool> --request <file | ->`: 요청 JSON을 임시 파일에 쓰고 경로를 넘기거나, `--request -`로 stdin에 넘긴다. preview 응답은 파일로 저장해 그대로 다음 요청에 넣는다. 성공하면 결과 JSON 한 줄을 stdout에 쓰고 종료 코드 0이다(`--pretty`는 들여쓰기). 도구 오류는 stderr에 JSON(`{"error","hint","tool"}` 또는 `{"code":-32602,"message",...}`)을 쓰고 종료 코드 1이다.
- 데이터 루트는 `--data-root`, 없으면 비어 있지 않은 `SPOT_LAB_DATA_ROOT`, 없으면 `data`다. CLI는 그 루트의 `.cli-endpoint.json`으로 실행 중인 서버를 찾는다. 데스크톱 앱의 루트는 `~/Library/Application Support/Sky Backcraft/research`다. 서버가 없으면 `NETWORK_UNAVAILABLE: no running spot-lab server owns data root …`가 나오며, 사용자에게 알린다. HTTP 프록시 변수가 있으면 `NO_PROXY=127.0.0.1`이 필요하다.
- 도구를 처음 부르기 전에 [storage_maintenance](references/cli-storage_maintenance.md), [resource_delete_preview](references/cli-resource_delete_preview.md), [resource_hard_delete](references/cli-resource_hard_delete.md) 중 해당 문서를 읽는다.
- 셸이 없는 에이전트는 실행할 명령과 요청 JSON을 그대로 사용자나 운영자에게 주고 결과를 붙여 달라고 요청한다. 실행한 척하거나 다른 MCP 도구로 대신하지 않는다. 삭제는 그 경우에도 preview 범위 승인 뒤에만 요청한다.

## 백업·WAL·물리 축소

- 백업 요청은 `storage_maintenance({action:"create_backup",request_id})`, 조회는 `list_backups`를 사용한다. 서버가 관리하는 receipt의 id/bytes/manifest_digest/source_identity_digest를 확인한다. 백업 생성은 클라이언트 다운로드나 restore 검증 완료와 다르다. arbitrary filesystem path를 제출하지 않는다.
- WAL 정리가 요청됐으면 `{action:"checkpoint",mode:"PASSIVE"|"RESTART"|"TRUNCATE"}`를 사용한다. `busy`, `busy_reason`, log_frames/checkpointed_frames와 before/after를 읽는다. TRUNCATE 후 WAL0 또는 SQLITE_BUSY를 그대로 보고하며 reader를 강제 종료하거나 빠르게 반복 호출하지 않는다.
- 파일 자체 축소 요청은 `{action:"compact"}`를 사용한다. 서버가 checkpoint→VACUUM→final checkpoint→integrity check를 수행한다. 반환 integrity가 ok인지와 reclaimed_bytes를 확인한다. 삭제마다 compact하지 않는다.
- checkpoint/compact/batch delete는 실행 중 compute/collection이 있으면 거절될 수 있다. 용량 점검을 위해 작업을 임의 취소하지 않는다. 작업 상태를 확인하고 허용되는 시점에 유한하게 재시도하거나 대기 사유를 보고한다.

## 삭제 대상 탐색

- `history_query(runs/jobs)`, `dataset_query(list)`, `policy_query(list)`로
  기간·상태 기준 후보를 식별한다. `FAILED`/`INTERRUPTED` 시도, 더 이상 참조하지
  않는 실험 run, 중복 수집 dataset이 일반적인 후보다.
- cascade 방향은 구현된 실제 계약을 따른다. **run 삭제는 그 run을 발행한 job·
  attempt 이력도 함께 지우고**, **dataset 삭제는 derived dataset·이를 포함한
  plan·해당 plan의 run·발행 job까지 연쇄**한다. dataset이나 policy는 run 삭제의
  역방향으로 자동 삭제되지 않는다.
- 공유 raw 응답·관측값은 살아 있는 참조가 있으면 보존되며, preview의 retained
  항목으로 표시된다.
- `storage_maintenance(action="retention_candidates",cutoff,keep_recent,offset,limit)`는 preview가 포함된 제안이다. cutoff/보관 기준은 사용자 요청을 따른다. 후보가 나왔다는 이유로 삭제 승인으로 간주하지 않는다.
- 활성(queued/running) job은 cascade를 지정해도 거부된다. 중단까지 요청 범위에 포함된 경우만 cancel하고 terminal을 확인한다. scheduler-owned recovery job은 직접 cancel/retry/delete로 우회하지 않고 schedule pause/get 경로와 보호 참조를 따른다.

## Preview → 승인 → 실행

1. `resource_delete_preview({kind, ...id})`를 호출한다. 반환값에는 삭제 대상,
   cascade 그룹, 차단 참조(blockers), 유지되는 공유 자원, 회수 가능 파일 bytes,
   `expires_at`(600초)이 담겨 있다.
2. cascade 그룹과 blockers를 **사용자에게 그대로 표시**한다. 특히 dataset·policy
   삭제 시 함께 사라지는 run 목록을 숨기지 않는다.
3. 구체적인 preview 대상·cascade 범위에 대한 사용자 승인이 있는지 확인한다. 후보 제시만으로 승인으로 간주하지 않는다. 일반 정리 요청에 정확한 삭제 범위가 없다면 preview를 먼저 준비해 범위 확정을 묻는다.
4. `resource_hard_delete({preview: <응답 전체>, cascade: <preview에 따라>})`를
   호출한다. preview의 `scope_digest`·`expires_at`·`confirmation_token`을 임의로
   수정하지 않는다. 범위가 바뀌었거나 만료되면 서버가 거절하므로 재발급한다.
5. 결과의 `deleted_db_rows`/`deleted_files`/`deleted_file_bytes`를
   보고하고, 남겨진 자원이 `result_query`·`dataset_query`로 여전히 접근 가능한지
   확인한다.

승인된 여러 대상은 `{action:"hard_delete_batch",requests:[{preview,cascade},...]}`로
처리할 수 있다. 현재 한도는 1~8건이며 각 요청의 전체 preview와 개별 cascade 승인이
필요하다. 범위가 겹치면 앞선 삭제가 뒤 preview를 stale하게 만들 수 있으므로 그대로
묶지 않는다. batch는 순차 처리하고 실패 시 중단하며 **앞선 삭제까지 rollback되는
원자적 transaction이 아니다**. 성공 batch의 최종 maintenance는 한 번의 checkpoint다.

오류/응답 손실이면 batch를 재전송하지 않는다. 원본 preview의 정확한 resource kind/id와
cascade 목록을 보관하고 해당 자원의 실제 읽기 도구로 존재 여부를 확인한다. 예를 들어
dataset_query(get), job_control(get), collection_schedule(get), portfolio_backtest(get)
또는 정책 목록의 완전한 pagination을 사용한다. 한 페이지에 없거나 조회 자체가 실패한
것을 삭제 완료로 보지 않는다. 현재 생존/명확한 미존재/조회 불가를 구분해 보고한다.
삭제 결과를 복원하는 공개 durable history는 없으므로 잃어버린 DeleteOutcome의 정확한
rows/files/bytes는 복원·추정하지 않는다. 상태 확인만 요청받았으면 여기서 멈춘다.
남은 대상의 재시도도 요청 범위에 있을 때만 새 preview로 변경된 범위·만료·승인을
확인하고 진행한다. 부분 삭제를 모두 성공 또는 모두 rollback으로 보고하지 않는다.

## 경계와 주의

- 삭제 후 DB 공간은 freelist로 돌아가 다음 쓰기에 재사용된다. 기존 `vacuumed` 필드는 checkpoint 의미이므로 physical VACUUM이나 실제 파일 축소 완료로 보고하지 않는다. 축소 증거는 명시적 compact 결과에서 읽는다.
- 삭제한 builtin 정책(S1~S5 등)은 재시작해도 자동 복원되지 않는다. 복원은
  운영자의 `spot-lab reseed-policies` 실행이 필요하다고 사용자에게 알린다.
- 정책 전용 인벤토리·삭제 미리보기·감사 이력과 승인 삭제는 `policy_delete_query`(`inventory`/`preview`/`audit`) 및 `policy_delete_write`(`delete`) 계약을 사용할 수 있으며, 활성 실시간 모의투자(`paper_session_write`) 또는 `LIVE` 자동매매(`automation_session_write`, `LIVE` 전용 — `MOCK` 생성은 퇴역했으므로 절대로 시작하지 않는다) 세션이 참조 중인 정책(`ACTIVE_REFERENCED`)은 차단되고 과거 실행 참조 정책(`HISTORICAL_ONLY`)은 명시적 확인 문구·cascade 승인 후에만 삭제한다.
- MCP를 통한 외부 Evidence 등록 기능은 퇴역해 제공되지 않는다(기존 저장된 evidence 행은 활성 작업 입력 보호 대상으로 유지된다).
- preview 만료(600초) 후에는 같은 대상이라도 재발급해서 실행한다. 만료된 토큰으로
  재시도하지 않는다.
- 승인된 bounded batch는 지원한다. 자동 정기 삭제나 TTL 정책을 임의로 만들지 않는다.
- 실제 연구 자료(사용자가 만든 run·정책·데이터셋)는 사용자가 가치를 판단한다.
  "오래됐다"는 이유로 삭제 대상에 올리지 않는다.

완료 보고에는 점검한 storage 수치, 삭제한 대상과 남긴 대상, 회수한 rows/files/
bytes, 삭제 후 접근 확인 결과를 구분해 적는다. 실행하지 않은 제안은 제안으로
남긴다.

## 작업 입력의 삭제 보호

현재 배포 서버에서 Queued/Running 작업이 사용하는 dataset·plan·raw·policy·evidence와
연결된 run/export 자원은 직접·cascade·batch 삭제의 보호 대상이다. Running 작업의
cancel 요청만으로 보호가 풀리지 않으며 worker의 마지막 저장소 사용 종료까지 유지된다.
preview 이후 새 소비 작업이 생기면 실행 때 다시 검사하므로 이전 preview로 우회하지 않는다.

삭제 차단을 풀려고 원본 파일을 지우거나 작업 상태를 직접 바꾸지 않는다. 작업 취소는
사용자가 요청한 범위에서만 수행하고 실제 종료·새 preview를 확인한다. 제출·재시도는
입력 존재와 파일 검증을 통과해야 하며, 사라진 입력의 실패를 성공/빈 결과로 해석하지 않는다.
입력 보호 구현은 [판단 기록·입력 보호 계약](../../docs/recorded-decisions-and-input-lifetime-2026-10-24.md)을 따르며,
새 스킬만으로 구형 운영 서버의 보호 기능이 배포됐다고 주장하지 않는다.

## 필요한 자료만 읽기

아래 상대 경로는 이 저장소 안에서 제공된다. 다른 환경으로 스킬만 옮겼다면 실제
MCP 스키마(CLI 전용 도구는 `spot-lab tool-schema`)를 확인하고, 필요한 문서/도구가 없으면 그 한계를 알린다.

- 저장·삭제 의미: [데이터 사전](../../docs/data-dictionary.md)의 저장 회계·하드
  삭제 절.
- 삭제 계약 스키마: [delete-resource](../../docs/schema/delete-resource.json),
  [delete-preview](../../docs/schema/delete-preview.json),
  [hard-delete-request](../../docs/schema/hard-delete-request.json).
- 관리 action/결과: [storage-maintenance-action](../../docs/schema/storage-maintenance-action.json), [storage-maintenance-result](../../docs/schema/storage-maintenance-result.json).
- 운영 관점 용량 정책: [운영 가이드](../../docs/operator-guide.md).
- 실험 실행이 필요하면 [backcraft-experiment](../backcraft-experiment/SKILL.md),
  남은 자료 분석은 [backcraft-results](../backcraft-results/SKILL.md)를 읽는다.
