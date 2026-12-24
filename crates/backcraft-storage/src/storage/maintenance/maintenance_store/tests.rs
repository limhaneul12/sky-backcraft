use super::*;
use crate::storage::test_support::time;
use backcraft_contracts::{
    DatasetId, DeleteBlockerClass, DeleteEntryKind, DeleteResource, HardDeleteRequest, PlanId,
    RequestId, ScheduleId, SuiteId,
};
use std::sync::atomic::Ordering;

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-maintenance-{label}-{}-{}",
            std::process::id(),
            super::super::super::TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).expect("create test root");
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ignored = fs::remove_dir_all(&self.0);
        if let Ok(backup_root) = managed_backup_root(&self.0) {
            let _ignored = fs::remove_dir_all(backup_root);
        }
    }
}

fn insert_job(store: &Store, id: &str, created_at: UtcTimestamp, status: &str) {
    let request_id = format!("request-{id}");
    store.connection.execute(
        "INSERT INTO jobs(id,request_id,normalized_input_digest,payload_kind,payload_json,current_attempt_number,current_status,created_at_ms) VALUES (?1,?2,?3,'run','{}',1,?4,?5)",
        params![
            id,
            request_id,
            ContentHash::of_bytes(id.as_bytes()).as_str(),
            status,
            timestamp_ms(created_at)
        ],
    ).expect("insert fixture job");
}

fn insert_plan(store: &Store, id: &PlanId) {
    store.connection.execute(
        "INSERT INTO plans(id,request_id,config_digest,input_digest,original_request_json,resolved_plan_json) VALUES (?1,?2,?3,?4,'{}','{}')",
        params![
            id.as_str(),
            format!("request-{}", id.as_str()),
            ContentHash::of_bytes(b"config").as_str(),
            ContentHash::of_bytes(b"input").as_str()
        ],
    ).expect("insert fixture plan");
}

fn insert_suite(store: &Store, id: &SuiteId, created_at: UtcTimestamp, plan: Option<&PlanId>) {
    store.connection.execute(
        "INSERT INTO research_suites(id,request_id,input_digest,status,created_at_ms,next_action_at_ms,frozen_json) VALUES (?1,?2,?3,'completed',?4,?4,'{}')",
        params![
            id.as_str(),
            format!("request-{}", id.as_str()),
            ContentHash::of_bytes(id.as_str().as_bytes()).as_str(),
            timestamp_ms(created_at)
        ],
    ).expect("insert fixture suite");
    if let Some(plan) = plan {
        store.connection.execute(
            "INSERT INTO research_suite_cases(id,suite_id,case_index,fold_index,phase,scenario_index,range_start_ms,range_end_ms,status,plan_id,job_id,attempt_id,run_id,causal_input_digest,failure_json) VALUES (?1,?2,0,NULL,'batch',0,0,1,'completed',?3,NULL,NULL,NULL,NULL,NULL)",
            params![format!("suite-case-{}", id.as_str()), id.as_str(), plan.as_str()],
        ).expect("insert fixture suite case");
    }
}

fn insert_dataset(store: &Store, id: &DatasetId) {
    let request = format!("request-{}", id.as_str());
    store
        .connection
        .execute(
            "INSERT INTO collections(request_id,normalized_request_digest,request_json) VALUES (?1,?2,'{}')",
            params![request, ContentHash::of_bytes(b"collection").as_str()],
        )
        .expect("insert fixture collection");
    store.connection.execute(
        "INSERT INTO datasets(id,request_id,normalized_request_digest,schema_version,status,coverage_start_ms,coverage_end_ms,row_count,normalizer_version,gap_policy,semantic_digest,provenance_digest,origin,manifest_json) VALUES (?1,?2,?3,'v1','COMPLETED',0,1,0,'v1','STRICT',?4,?5,'EXCHANGE_OBSERVED','{}')",
        params![
            id.as_str(),
            format!("request-{}", id.as_str()),
            ContentHash::of_bytes(b"normalized").as_str(),
            ContentHash::of_bytes(b"semantic").as_str(),
            ContentHash::of_bytes(b"provenance").as_str()
        ],
    ).expect("insert fixture dataset");
}

#[test]
fn managed_backup_is_verified_idempotent_and_reconciles_a_lost_receipt() {
    let root = TempRoot::new("backup-reconcile");
    let mut store = Store::open(&root.0).expect("open store");
    let request = RequestId::new("backup-request").expect("request ID");
    let first = store
        .create_managed_backup(&request, time("2024-01-01T00:00:00Z"))
        .expect("create verified backup");
    let backup_path = managed_backup_root(&root.0)
        .expect("backup root")
        .join(first.id.as_str());
    let restored_root = TempRoot::new("backup-restored");
    let restored = Store::restore(&backup_path, &restored_root.0).expect("restore managed backup");
    restored
        .storage_accounting()
        .expect("restored store remains readable");
    let repeated = store
        .create_managed_backup(&request, time("2024-01-01T00:01:00Z"))
        .expect("read same verified receipt");
    assert_eq!(first, repeated);

    store
        .connection
        .execute(
            "DELETE FROM managed_backups WHERE id=?1",
            [first.id.as_str()],
        )
        .expect("simulate lost receipt after rename");
    let reconciled = store
        .create_managed_backup(&request, time("2024-01-01T00:02:00Z"))
        .expect("reconcile verified renamed backup");
    assert_eq!(reconciled.id, first.id);
    assert_eq!(reconciled.bytes, first.bytes);
    assert_eq!(reconciled.manifest_digest, first.manifest_digest);
    assert_eq!(
        reconciled.source_identity_digest,
        first.source_identity_digest
    );
    assert_eq!(store.list_managed_backups().expect("list").total_count, 1);
}

#[test]
fn recorded_backup_with_missing_directory_is_listed_marked_and_deletable() {
    let root = TempRoot::new("backup-missing-dir");
    let mut store = Store::open(&root.0).expect("open store");
    let receipt = store
        .create_managed_backup(
            &RequestId::new("missing-request").expect("request ID"),
            time("2024-01-01T00:00:00Z"),
        )
        .expect("create verified backup");
    fs::remove_dir_all(managed_backup_root(&root.0).expect("backup root"))
        .expect("operator removed the whole backup namespace");

    let page = store
        .list_managed_backups()
        .expect("stale record does not fail the list");
    assert_eq!(page.total_count, 1);
    assert_eq!(
        page.items[0].unverifiable_reason,
        Some(ManagedBackupUnverifiableReason::DirectoryMissing)
    );

    let preview = store
        .delete_preview(
            &DeleteResource::Backup {
                backup_id: receipt.id.clone(),
            },
            time("2024-01-02T00:00:00Z"),
        )
        .expect("stale backup preview");
    store
        .execute_hard_delete(
            &HardDeleteRequest {
                preview,
                cascade: false,
            },
            time("2024-01-02T00:01:00Z"),
        )
        .expect("delete stale backup record");
    assert_eq!(store.list_managed_backups().expect("list").total_count, 0);
}

#[test]
fn restore_of_a_missing_managed_backup_is_a_typed_refusal() {
    let root = TempRoot::new("backup-missing-restore");
    let mut store = Store::open(&root.0).expect("open store");
    let receipt = store
        .create_managed_backup(
            &RequestId::new("missing-restore").expect("request ID"),
            time("2024-01-01T00:00:00Z"),
        )
        .expect("create verified backup");
    let backup_root = managed_backup_root(&root.0).expect("backup root");
    fs::remove_dir_all(&backup_root).expect("remove backup namespace");
    let restored_root = TempRoot::new("backup-missing-restored");

    assert!(matches!(
        Store::restore(backup_root.join(receipt.id.as_str()), &restored_root.0),
        Err(LabError::DataCorrupt(_))
    ));
}

#[test]
fn incomplete_deterministic_backup_is_rejected_without_overwrite() {
    let root = TempRoot::new("backup-partial");
    let mut store = Store::open(&root.0).expect("open store");
    let request = RequestId::new("partial-request").expect("request ID");
    let id = BackupId::from_seed(request.as_str());
    let backup_root = managed_backup_root(&root.0).expect("backup root");
    fs::create_dir(&backup_root).expect("create backup root");
    let destination = backup_root.join(id.as_str());
    fs::create_dir(&destination).expect("create partial destination");
    fs::write(destination.join("sentinel"), b"do-not-overwrite").expect("write sentinel");

    assert!(
        store
            .create_managed_backup(&request, time("2024-01-01T00:00:00Z"))
            .is_err()
    );
    assert_eq!(
        fs::read(destination.join("sentinel")).expect("sentinel remains"),
        b"do-not-overwrite"
    );
    assert_eq!(
        store
            .list_managed_backups()
            .expect("empty list")
            .total_count,
        0
    );
}

#[test]
fn lost_receipt_reconciliation_cannot_bypass_the_aggregate_byte_cap() {
    let root = TempRoot::new("backup-cap-reconcile");
    let mut store = Store::open(&root.0).expect("open store");
    let request = RequestId::new("capped-request").expect("request ID");
    let receipt = store
        .create_managed_backup(&request, time("2024-01-01T00:00:00Z"))
        .expect("create verified backup");
    let backup_root = managed_backup_root(&root.0).expect("backup root");
    let backup_path = backup_root.join(receipt.id.as_str());
    let manifest_before = fs::read(backup_path.join("backup-manifest.json")).expect("manifest");
    store
        .connection
        .execute(
            "DELETE FROM managed_backups WHERE id=?1",
            [receipt.id.as_str()],
        )
        .expect("simulate receipt loss");

    let filler_id = BackupId::from_seed("cap-filler");
    let filler_root = backup_root.join(filler_id.as_str());
    fs::create_dir(&filler_root).expect("create filler backup directory");
    let filler = fs::File::create(filler_root.join("sparse-cap-filler")).expect("create filler");
    filler
        .set_len(MAX_MANAGED_BACKUP_BYTES - receipt.bytes)
        .expect("set exact-cap sparse length");
    let reconciled = store
        .create_managed_backup(&request, time("2024-01-01T00:01:00Z"))
        .expect("exact aggregate cap remains receiptable");
    assert_eq!(reconciled.id, receipt.id);

    store
        .connection
        .execute(
            "DELETE FROM managed_backups WHERE id=?1",
            [receipt.id.as_str()],
        )
        .expect("simulate second receipt loss");
    filler
        .set_len(MAX_MANAGED_BACKUP_BYTES - receipt.bytes + 1)
        .expect("exceed cap by one logical byte");
    assert!(matches!(
        store.create_managed_backup(&request, time("2024-01-01T00:02:00Z")),
        Err(LabError::OutcomeUnknown(_))
    ));
    let receipt_count: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM managed_backups", [], |row| row.get(0))
        .expect("receipt count");
    assert_eq!(receipt_count, 0);
    assert_eq!(
        fs::read(backup_path.join("backup-manifest.json")).expect("manifest remains"),
        manifest_before
    );
    assert_eq!(
        fs::metadata(filler_root.join("sparse-cap-filler"))
            .expect("filler remains")
            .len(),
        MAX_MANAGED_BACKUP_BYTES - receipt.bytes + 1
    );
}

#[test]
fn lost_receipt_reconciliation_cannot_bypass_the_backup_count_cap() {
    let root = TempRoot::new("backup-count-reconcile");
    let mut store = Store::open(&root.0).expect("open store");
    let request = RequestId::new("counted-request").expect("request ID");
    let receipt = store
        .create_managed_backup(&request, time("2024-01-01T00:00:00Z"))
        .expect("create verified backup");
    store
        .connection
        .execute(
            "DELETE FROM managed_backups WHERE id=?1",
            [receipt.id.as_str()],
        )
        .expect("simulate receipt loss");
    let backup_root = managed_backup_root(&root.0).expect("backup root");
    for index in 0..MAX_MANAGED_BACKUPS {
        let id = BackupId::from_seed(&format!("count-filler-{index}"));
        fs::create_dir(backup_root.join(id.as_str())).expect("create filler directory");
    }

    assert!(matches!(
        store.create_managed_backup(&request, time("2024-01-01T00:01:00Z")),
        Err(LabError::OutcomeUnknown(_))
    ));
    let receipt_count: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM managed_backups", [], |row| row.get(0))
        .expect("receipt count");
    assert_eq!(receipt_count, 0);
    assert!(
        backup_root
            .join(receipt.id.as_str())
            .join("backup-manifest.json")
            .is_file()
    );
}

#[test]
fn retention_listing_is_pure_deterministic_and_excludes_suite_lineage() {
    let root = TempRoot::new("retention-pure");
    let mut store = Store::open(&root.0).expect("open store");
    insert_job(
        &store,
        "job-protected",
        time("2024-01-01T00:00:00Z"),
        "COMPLETED",
    );
    insert_job(&store, "job-old", time("2024-01-02T00:00:00Z"), "COMPLETED");
    insert_job(&store, "job-new", time("2024-01-03T00:00:00Z"), "COMPLETED");
    let suite = SuiteId::new("suite-protector").expect("suite ID");
    insert_suite(&store, &suite, time("2024-01-04T00:00:00Z"), None);
    store.connection.execute(
        "INSERT INTO research_suite_cases(id,suite_id,case_index,fold_index,phase,scenario_index,range_start_ms,range_end_ms,status,plan_id,job_id,attempt_id,run_id,causal_input_digest,failure_json) VALUES ('suite-case-protected',?1,0,NULL,'batch',0,0,1,'completed',NULL,NULL,NULL,NULL,NULL,NULL)",
        [suite.as_str()],
    ).expect("insert case");
    // Link the protected job after creating the minimal attempt required by the schema.
    store.connection.execute(
        "INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,state_json,progress_stage,committed_records,last_committed_event_seq,queued_at_ms,started_at_ms,ended_at_ms,cancel_requested_at_ms) VALUES ('attempt-protected','job-protected',1,?1,'COMPLETED','{}','completed',0,0,0,0,1,NULL)",
        [ContentHash::of_bytes(b"attempt").as_str()],
    ).expect("insert attempt");
    store.connection.execute(
        "UPDATE research_suite_cases SET job_id='job-protected',attempt_id='attempt-protected' WHERE id='suite-case-protected'",
        [],
    ).expect("link protected job");

    let before: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))
        .expect("count before");
    let first = store
        .retention_candidates(
            time("2024-02-01T00:00:00Z"),
            1,
            0,
            100,
            time("2024-02-02T00:00:00Z"),
        )
        .expect("retention candidates");
    let second = store
        .retention_candidates(
            time("2024-02-01T00:00:00Z"),
            1,
            0,
            100,
            time("2024-02-02T00:00:00Z"),
        )
        .expect("repeat candidates");
    assert_eq!(
        serde_json::to_value(&first).expect("serialize"),
        serde_json::to_value(&second).expect("serialize")
    );
    assert!(first.items.iter().any(|candidate| {
        candidate.resource
            == DeleteResource::Job {
                job_id: backcraft_contracts::JobId::new("job-old").expect("job ID"),
            }
    }));
    assert!(!first.items.iter().any(|candidate| {
        candidate.resource
            == DeleteResource::Job {
                job_id: backcraft_contracts::JobId::new("job-protected").expect("job ID"),
            }
    }));
    let protected = store
        .delete_preview(
            &DeleteResource::Job {
                job_id: backcraft_contracts::JobId::new("job-protected").expect("job ID"),
            },
            time("2024-02-02T00:00:00Z"),
        )
        .expect("protected job preview");
    assert!(protected.blockers.iter().any(|blocker| {
        blocker.class == DeleteBlockerClass::ProtectedReference
            && blocker.reference == "suite:suite-protector"
    }));
    assert!(
        store
            .execute_hard_delete(
                &HardDeleteRequest {
                    preview: protected,
                    cascade: true,
                },
                time("2024-02-02T00:01:00Z"),
            )
            .is_err()
    );
    let after: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM jobs", [], |row| row.get(0))
        .expect("count after");
    assert_eq!(before, after);
}

#[test]
fn suite_preview_delete_releases_links_and_retains_ordinary_plan() {
    let root = TempRoot::new("suite-delete");
    let mut store = Store::open(&root.0).expect("open store");
    let plan = PlanId::new("plan-retained").expect("plan ID");
    insert_plan(&store, &plan);
    let suite = SuiteId::new("suite-delete").expect("suite ID");
    insert_suite(&store, &suite, time("2024-01-01T00:00:00Z"), Some(&plan));
    let preview = store
        .delete_preview(
            &DeleteResource::Suite {
                suite_id: suite.clone(),
            },
            time("2024-02-01T00:00:00Z"),
        )
        .expect("suite preview");
    assert!(!preview.cascade_required);
    assert!(
        preview
            .retained_shared
            .iter()
            .any(|group| group.kind == DeleteEntryKind::Plan && group.count == 1)
    );
    store
        .execute_hard_delete(
            &HardDeleteRequest {
                preview,
                cascade: false,
            },
            time("2024-02-01T00:01:00Z"),
        )
        .expect("delete suite links");
    let suite_count: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM research_suites", [], |row| row.get(0))
        .expect("suite count");
    let plan_count: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM plans WHERE id=?1",
            [plan.as_str()],
            |row| row.get(0),
        )
        .expect("plan count");
    assert_eq!(suite_count, 0);
    assert_eq!(plan_count, 1);
}

#[test]
fn schedule_preview_delete_releases_links_and_retains_last_success_dataset() {
    let root = TempRoot::new("schedule-delete");
    let mut store = Store::open(&root.0).expect("open store");
    let dataset = DatasetId::new("dataset-retained").expect("dataset ID");
    insert_dataset(&store, &dataset);
    let schedule = ScheduleId::new("schedule-delete").expect("schedule ID");
    store.connection.execute(
        "INSERT INTO collection_schedules(id,request_id,input_digest,status,created_at_ms,next_action_at_ms,request_json,last_success_dataset_id,last_success_boundary_ms,failure_json) VALUES (?1,'request-schedule-delete',?2,'paused',0,0,'{}',?3,1,NULL)",
        params![
            schedule.as_str(),
            ContentHash::of_bytes(b"schedule").as_str(),
            dataset.as_str()
        ],
    ).expect("insert fixture schedule");
    let preview = store
        .delete_preview(
            &DeleteResource::Schedule {
                schedule_id: schedule,
            },
            time("2024-02-01T00:00:00Z"),
        )
        .expect("schedule preview");
    assert!(
        preview
            .retained_shared
            .iter()
            .any(|group| group.kind == DeleteEntryKind::Dataset && group.count == 1)
    );
    store
        .execute_hard_delete(
            &HardDeleteRequest {
                preview,
                cascade: false,
            },
            time("2024-02-01T00:01:00Z"),
        )
        .expect("delete schedule links");
    let schedule_count: i64 = store
        .connection
        .query_row("SELECT COUNT(*) FROM collection_schedules", [], |row| {
            row.get(0)
        })
        .expect("schedule count");
    let dataset_count: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM datasets WHERE id=?1",
            [dataset.as_str()],
            |row| row.get(0),
        )
        .expect("dataset count");
    assert_eq!(schedule_count, 0);
    assert_eq!(dataset_count, 1);
}

#[test]
fn managed_backup_uses_the_common_preview_and_journal_delete_engine() {
    let root = TempRoot::new("backup-delete");
    let mut store = Store::open(&root.0).expect("open store");
    let receipt = store
        .create_managed_backup(
            &RequestId::new("delete-backup").expect("request ID"),
            time("2024-01-01T00:00:00Z"),
        )
        .expect("create backup");
    let backup_path = managed_backup_root(&root.0)
        .expect("backup root")
        .join(receipt.id.as_str());
    let preview = store
        .delete_preview(
            &DeleteResource::Backup {
                backup_id: receipt.id.clone(),
            },
            time("2024-01-02T00:00:00Z"),
        )
        .expect("backup preview");
    assert_eq!(preview.exclusive_file_count, 1);
    assert_eq!(preview.reclaimable_file_bytes, Some(receipt.bytes));
    store
        .execute_hard_delete(
            &HardDeleteRequest {
                preview,
                cascade: false,
            },
            time("2024-01-02T00:01:00Z"),
        )
        .expect("delete backup");
    assert!(!backup_path.exists());
    assert_eq!(
        store
            .list_managed_backups()
            .expect("empty list")
            .total_count,
        0
    );
}

#[test]
fn active_managed_child_blocks_parent_deletion() {
    let root = TempRoot::new("active-child");
    let store = Store::open(&root.0).expect("open store");
    insert_job(&store, "job-active", time("2024-01-01T00:00:00Z"), "QUEUED");
    store.connection.execute(
        "INSERT INTO job_attempts(id,job_id,attempt_number,input_digest,status,state_json,progress_stage,committed_records,last_committed_event_seq,queued_at_ms,started_at_ms,ended_at_ms,cancel_requested_at_ms) VALUES ('attempt-active','job-active',1,?1,'QUEUED','{}','queued',0,0,0,NULL,NULL,NULL)",
        [ContentHash::of_bytes(b"active").as_str()],
    ).expect("insert active attempt");
    let suite = SuiteId::new("suite-active").expect("suite ID");
    insert_suite(&store, &suite, time("2024-01-01T00:00:00Z"), None);
    store.connection.execute(
        "INSERT INTO research_suite_cases(id,suite_id,case_index,fold_index,phase,scenario_index,range_start_ms,range_end_ms,status,plan_id,job_id,attempt_id,run_id,causal_input_digest,failure_json) VALUES ('suite-case-active',?1,0,NULL,'batch',0,0,1,'queued',NULL,'job-active','attempt-active',NULL,NULL,NULL)",
        [suite.as_str()],
    ).expect("insert active case");
    let preview = store
        .delete_preview(
            &DeleteResource::Suite { suite_id: suite },
            time("2024-01-02T00:00:00Z"),
        )
        .expect("preview");
    assert!(preview.blockers.iter().any(|blocker| {
        blocker.class == DeleteBlockerClass::ActiveJob && blocker.reference == "job:job-active"
    }));
}

#[test]
fn stopped_paper_sessions_rank_in_retention_and_reclaim_exclusive_observations() {
    let root = TempRoot::new("paper-retention");
    let mut store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute(
            "INSERT INTO policies(policy_id,family,origin,created_at_ms,head_revision_id,revision_count,name) VALUES ('pol-1','s1','USER',0,'rev-1',1,'pol-1')",
            [],
        )
        .expect("insert policy");
    store
        .connection
        .execute(
            "INSERT INTO policy_revisions(policy_id,revision_id,revision_number,parent_revision_id,request_id,request_digest,definition_digest,created_at_ms,name,definition_json) VALUES ('pol-1','rev-1',1,NULL,'req-pol-1',?1,?1,0,'pol-1','{}')",
            [ContentHash::of_bytes(b"pol-1").as_str()],
        )
        .expect("insert revision");
    for (id, state, created_at, stopped_at) in [
        (
            "paper-old",
            "STOPPED",
            "2024-01-01T00:00:00Z",
            Some("2024-01-01T01:00:00Z"),
        ),
        (
            "paper-new",
            "STOPPED",
            "2024-01-02T00:00:00Z",
            Some("2024-01-02T01:00:00Z"),
        ),
        ("paper-running", "RUNNING", "2024-01-01T00:00:00Z", None),
    ] {
        store
            .connection
            .execute(
                "INSERT INTO paper_sessions(session_id,origin_request_id,state,sequence,schema_version,engine_version,policy_id,policy_revision_id,policy_ref_json,decision_interval,execution_resolution,latency_ms,execution_json,markets_json,created_at_utc,started_at_utc,paused_at_utc,stopped_at_utc,last_evaluated_at_utc,event_count,recovery_reason,view_json) VALUES (?1,?2,?3,1,'v1','v1','pol-1','rev-1','{}','m5','m5',0,'{}','[]',?4,?4,NULL,?5,NULL,1,NULL,'{}')",
                params![id, format!("req-{id}"), state, created_at, stopped_at],
            )
            .expect("insert paper session");
    }
    store
        .connection
        .execute(
            "INSERT INTO candle_observations(id,market,interval,open_time_ms,close_time_ms,open_decimal,high_decimal,low_decimal,close_decimal,volume_decimal,quote_turnover_decimal,completed,content_digest,observation_json) VALUES ('obs-exclusive','KRW-BTC','m5',0,300000,'1','1','1','1','1','1',1,?1,'{}')",
            [ContentHash::of_bytes(b"obs-exclusive").as_str()],
        )
        .expect("insert exclusive observation");
    store
        .connection
        .execute(
            "INSERT INTO paper_session_events(session_id,sequence,market,kind,occurred_at_utc,event_json) VALUES ('paper-old',1,'KRW-BTC','CANDLE_PROCESSED','2024-01-01T00:05:00Z','{\"candle\":{\"observation_id\":\"obs-exclusive\"}}')",
            [],
        )
        .expect("insert paper event");

    let page = store
        .retention_candidates(
            time("2024-02-01T00:00:00Z"),
            1,
            0,
            100,
            time("2024-02-02T00:00:00Z"),
        )
        .expect("retention candidates");
    let old_resource = DeleteResource::PaperSession {
        session_id: backcraft_contracts::PaperSessionId::new("paper-old").expect("session ID"),
    };
    let candidate = page
        .items
        .iter()
        .find(|item| item.resource == old_resource)
        .expect("old stopped paper session is a retention candidate");
    assert!(!page.items.iter().any(|item| {
        item.resource
            == DeleteResource::PaperSession {
                session_id: backcraft_contracts::PaperSessionId::new("paper-running")
                    .expect("session ID"),
            }
    }));

    store
        .execute_hard_delete(
            &HardDeleteRequest {
                preview: candidate.preview.clone(),
                cascade: false,
            },
            time("2024-02-02T00:01:00Z"),
        )
        .expect("delete old paper session");
    let obs_remaining: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM candle_observations WHERE id='obs-exclusive'",
            [],
            |row| row.get(0),
        )
        .expect("count remaining exclusive observation");
    assert_eq!(obs_remaining, 0);
}

#[test]
fn compact_database_prunes_aged_orphan_raw_objects_and_idle_paper_event_traces() {
    let root = TempRoot::new("compact-gc");
    let mut store = Store::open(&root.0).expect("open store");
    for (id, rel, persisted_at_ms) in [
        ("raw-aged-orphan", "raw/aa/raw-aged-orphan", 1_000_i64),
        (
            "raw-recent-orphan",
            "raw/bb/raw-recent-orphan",
            2_000_000_i64,
        ),
        ("raw-referenced", "raw/cc/raw-referenced", 1_000_i64),
    ] {
        let dir = root.0.join(rel);
        fs::create_dir_all(&dir).expect("create raw dir");
        fs::write(dir.join("body.bin.zst"), b"payload").expect("write raw payload");
        store
            .connection
            .execute(
                "INSERT INTO raw_objects(id,relative_path,source_url,fetched_at_ms,persisted_at_ms,http_status,remaining_req,raw_sha256,compressed_sha256,raw_bytes,compressed_bytes,origin,object_json) VALUES (?1,?2,'https://api.upbit.com/v1/candles',?3,?3,200,NULL,?4,?4,7,7,'EXCHANGE_OBSERVED','{}')",
                params![
                    id,
                    rel,
                    persisted_at_ms,
                    ContentHash::of_bytes(id.as_bytes()).as_str()
                ],
            )
            .expect("insert raw object");
    }
    store
        .connection
        .execute(
            "INSERT INTO candle_observations(id,market,interval,open_time_ms,close_time_ms,open_decimal,high_decimal,low_decimal,close_decimal,volume_decimal,quote_turnover_decimal,completed,content_digest,observation_json) VALUES ('obs-ref','KRW-BTC','m5',0,300000,'1','1','1','1','1','1',1,?1,'{}')",
            [ContentHash::of_bytes(b"obs-ref").as_str()],
        )
        .expect("insert observation");
    store
        .connection
        .execute(
            "INSERT INTO observation_raw_objects(observation_id,raw_object_id,position) VALUES ('obs-ref','raw-referenced',0)",
            [],
        )
        .expect("link observation raw object");

    store
        .connection
        .execute(
            "INSERT INTO policies(policy_id,family,origin,created_at_ms,head_revision_id,revision_count,name) VALUES ('pol-gc','s1','USER',0,'rev-gc',1,'pol-gc')",
            [],
        )
        .expect("insert policy");
    store
        .connection
        .execute(
            "INSERT INTO policy_revisions(policy_id,revision_id,revision_number,parent_revision_id,request_id,request_digest,definition_digest,created_at_ms,name,definition_json) VALUES ('pol-gc','rev-gc',1,NULL,'req-pol-gc',?1,?1,0,'pol-gc','{}')",
            [ContentHash::of_bytes(b"pol-gc").as_str()],
        )
        .expect("insert revision");
    store
        .connection
        .execute(
            "INSERT INTO paper_sessions(session_id,origin_request_id,state,sequence,schema_version,engine_version,policy_id,policy_revision_id,policy_ref_json,decision_interval,execution_resolution,latency_ms,execution_json,markets_json,created_at_utc,started_at_utc,paused_at_utc,stopped_at_utc,last_evaluated_at_utc,event_count,recovery_reason,view_json) VALUES ('paper-gc','req-paper-gc','RUNNING',300,'v1','v1','pol-gc','rev-gc','{}','m5','m5',0,'{}','[]','2024-01-01T00:00:00Z','2024-01-01T00:00:00Z',NULL,NULL,NULL,300,NULL,'{}')",
            [],
        )
        .expect("insert paper session");
    for (seq, outcome) in [
        (10_i64, "NO_ACTION"),
        (50_i64, "NO_ACTION"),
        (100_i64, "EXECUTED"),
        (290_i64, "NO_ACTION"),
    ] {
        let json = format!(
            "{{\"sequence\":{seq},\"kind\":\"CANDLE_PROCESSED\",\"signals\":[{{\"outcome\":\"{outcome}\",\"policy_trace\":{{\"condition_trace\":[]}},\"decision_trace\":{{\"steps\":[]}}}}],\"orders\":[],\"order_events\":[],\"fills\":[],\"episodes\":[]}}"
        );
        store
            .connection
            .execute(
                "INSERT INTO paper_session_events(session_id,sequence,market,kind,occurred_at_utc,event_json) VALUES ('paper-gc',?1,'KRW-BTC','CANDLE_PROCESSED','2024-01-01T00:05:00Z',?2)",
                params![seq, json],
            )
            .expect("insert paper event");
    }

    store.compact_database().expect("compact database");

    assert!(!root.0.join("raw/aa/raw-aged-orphan").exists());
    assert!(root.0.join("raw/bb/raw-recent-orphan").exists());
    assert!(root.0.join("raw/cc/raw-referenced").exists());

    let has_trace = |seq: i64| -> bool {
        store
            .connection
            .query_row(
                "SELECT json_extract(event_json, '$.signals[0].policy_trace') IS NOT NULL FROM paper_session_events WHERE session_id='paper-gc' AND sequence=?1",
                [seq],
                |row| row.get(0),
            )
            .expect("query trace presence")
    };
    assert!(!has_trace(10), "aged idle event trace should be stripped");
    assert!(
        has_trace(50),
        "idle event within 64 sequences before an actionable event must retain trace"
    );
    assert!(has_trace(100), "actionable event must retain trace");
    assert!(has_trace(290), "recent idle event must retain trace");
}

#[test]
fn database_health_diagnostics_enumerates_tables_and_indexes() {
    let root = TempRoot::new("diag-tables");
    let store = Store::open(&root.0).expect("open store");

    // Seed candle_observations
    store
        .connection
        .execute(
            "INSERT INTO candle_observations(\
            id,market,interval,open_time_ms,close_time_ms,\
            open_decimal,high_decimal,low_decimal,close_decimal,\
            volume_decimal,quote_turnover_decimal,completed,content_digest,observation_json\
         ) VALUES (\
            'obs-1','KRW-BTC','1m',1000,2000,\
            '100','110','90','105',\
            '1.5','150',1,'digest-1','{}'\
         )",
            [],
        )
        .expect("insert fixture candle observation");

    // Seed automation_sessions and automation_session_events
    store
        .connection
        .execute(
            "INSERT INTO automation_sessions(\
            session_id,start_request_id,account_identity,mode,state,sequence,\
            policy_ref_json,frozen_policy_json,market,decision_interval,\
            risk_json,checkpoint_json,created_at_utc,updated_at_utc\
         ) VALUES (\
            'sess-1','req-sess-1','acc-1','MOCK','RUNNING',1,\
            '{}','{}','KRW-BTC','1m',\
            '{}','{}','2024-01-01T00:00:00Z','2024-01-01T00:00:00Z'\
         )",
            [],
        )
        .expect("insert fixture automation session");

    store
        .connection
        .execute(
            "INSERT INTO automation_session_events(session_id,sequence,kind,at_utc,detail_json) \
         VALUES ('sess-1',1,'STARTED','2024-01-01T00:00:00Z','{}')",
            [],
        )
        .expect("insert fixture automation session event");

    let diag = store
        .database_health_diagnostics()
        .expect("run health diagnostics");

    // Verify basic SQLite physical metrics
    assert!(diag.page_size > 0, "page size must be positive");
    assert!(diag.total_pages > 0, "total page count must be positive");

    // Verify candle_observations table stats
    let candle_table = diag
        .tables
        .iter()
        .find(|t| t.name == "candle_observations")
        .expect("candle_observations table present in diagnostics");
    assert_eq!(candle_table.row_count, 1);
    assert!(
        candle_table.page_count > 0,
        "candle_observations page count must be positive"
    );
    assert!(
        candle_table.estimated_bytes > 0,
        "estimated bytes must be positive"
    );
    assert!(
        candle_table
            .indexes
            .iter()
            .any(|idx| idx.name == "candle_observations_slot"),
        "candle_observations_slot index must be enumerated under candle_observations"
    );

    // Verify automation_session_events table stats
    let event_table = diag
        .tables
        .iter()
        .find(|t| t.name == "automation_session_events")
        .expect("automation_session_events table present in diagnostics");
    assert_eq!(event_table.row_count, 1);
    assert!(
        event_table.page_count > 0,
        "automation_session_events page count must be positive"
    );
    assert!(
        event_table.estimated_bytes > 0,
        "estimated bytes must be positive"
    );

    // Verify other schema tables are enumerated
    assert!(diag.tables.iter().any(|t| t.name == "jobs"));
    assert!(diag.tables.iter().any(|t| t.name == "plans"));
    assert!(diag.tables.iter().any(|t| t.name == "runs"));
}

#[test]
fn database_health_diagnostics_reports_wal_frames_without_checkpointing() {
    let root = TempRoot::new("diag-wal");
    let store = Store::open(&root.0).expect("open store");

    // Initial check: database in WAL mode has page size defined
    let initial_diag = store
        .database_health_diagnostics()
        .expect("initial diagnostics");
    assert_eq!(initial_diag.wal_health.page_size, initial_diag.page_size);

    // Open an external concurrent read connection to hold a read transaction snapshot
    let reader =
        rusqlite::Connection::open(root.0.join(DATABASE_FILE)).expect("open reader connection");
    reader
        .execute_batch("BEGIN DEFERRED; SELECT count(*) FROM jobs;")
        .expect("acquire read lock snapshot");

    // Perform multiple writes on store connection while reader holds old snapshot
    for i in 0..10 {
        insert_job(
            &store,
            &format!("wal-lag-job-{i}"),
            time("2024-01-01T00:00:00Z"),
            "completed",
        );
    }

    // Capture the WAL state without changing it, then verify diagnostics are
    // observational and do not advance the checkpoint.
    let before_diagnostics: (i64, i64, i64) = store
        .connection
        .query_row("PRAGMA wal_checkpoint(NOOP);", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("read WAL state before diagnostics");
    let lag_diag = store
        .database_health_diagnostics()
        .expect("diagnostics during lag");
    let after_diagnostics: (i64, i64, i64) = store
        .connection
        .query_row("PRAGMA wal_checkpoint(NOOP);", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("read WAL state after diagnostics");
    assert_eq!(
        after_diagnostics, before_diagnostics,
        "read-only diagnostics must not change WAL checkpoint state"
    );
    assert!(
        lag_diag.wal_health.total_frames > 0,
        "total WAL frames must be non-zero after writes"
    );
    assert!(
        lag_diag.wal_health.wal_bytes > 0,
        "WAL file size must be non-zero after writes"
    );
    assert!(
        lag_diag.wal_health.uncheckpointed_frame_lag > 0,
        "uncheckpointed frame lag must be positive when reader holds back the checkpoint (total: {}, checkpointed: {})",
        lag_diag.wal_health.total_frames,
        lag_diag.wal_health.checkpointed_frames
    );

    // Release reader lock
    drop(reader);

    // Diagnostics remain read-only even after the blocking reader exits.
    let before_explicit_checkpoint: (i64, i64, i64) = store
        .connection
        .query_row("PRAGMA wal_checkpoint(NOOP);", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("read WAL state after reader release");
    let still_lagging_diag = store
        .database_health_diagnostics()
        .expect("diagnostics after reader release");
    assert_eq!(
        still_lagging_diag.wal_health.uncheckpointed_frame_lag,
        lag_diag.wal_health.uncheckpointed_frame_lag,
        "read-only diagnostics must not clear lag after the reader releases"
    );
    assert_eq!(
        still_lagging_diag.wal_health.checkpointed_frames, lag_diag.wal_health.checkpointed_frames,
        "read-only diagnostics must preserve measured checkpointed frames"
    );
    assert!(
        still_lagging_diag.wal_health.uncheckpointed_frame_lag > 0,
        "lag remains until an explicit checkpoint"
    );
    let after_diagnostics: (i64, i64, i64) = store
        .connection
        .query_row("PRAGMA wal_checkpoint(NOOP);", [], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .expect("read WAL state after read-only diagnostics");
    assert_eq!(after_diagnostics, before_explicit_checkpoint);

    store
        .checkpoint_wal(backcraft_contracts::CheckpointMode::Passive)
        .expect("explicit passive checkpoint");
    let cleared_diag = store
        .database_health_diagnostics()
        .expect("diagnostics after explicit checkpoint");
    assert_eq!(
        cleared_diag.wal_health.uncheckpointed_frame_lag, 0,
        "explicit checkpoint clears lag once the blocking reader is released"
    );
    assert!(
        !cleared_diag.wal_health.busy,
        "WAL must not be busy after reader release"
    );
}

#[test]
fn storage_growth_compares_exact_bytes_and_signed_rates_for_controlled_samples() {
    let root = TempRoot::new("growth");
    let store = Store::open(&root.0).expect("open store");

    let start = time("2024-01-01T00:00:00Z");
    let first = store
        .storage_growth(None, start)
        .expect("first growth observation");
    assert!(
        first.comparison.is_none(),
        "first observation has no comparison"
    );
    assert_eq!(first.sample.observed_at_utc, start);
    let first_json = serde_json::to_value(&first).expect("serialize first observation");
    assert!(
        first_json.get("comparison").is_none(),
        "an absent comparison stays absent instead of being reported as zero"
    );
    assert_eq!(
        first.sample.usage.exports_bytes, 0,
        "an absent exports directory is an exact zero-byte measurement"
    );
    let sample_json = serde_json::to_vec(&first.sample).expect("serialize growth sample");
    let mut growth_request = br#"{"action":"growth","earlier":"#.to_vec();
    growth_request.extend_from_slice(&sample_json);
    growth_request.push(b'}');
    let parsed_request: backcraft_contracts::StorageMaintenanceAction =
        serde_json::from_slice(&growth_request).expect("round-trip sample in Growth request");
    assert!(matches!(
        parsed_request,
        backcraft_contracts::StorageMaintenanceAction::Growth { earlier: Some(_) }
    ));

    let unchanged = store
        .storage_growth(Some(&first.sample), time("2024-01-01T00:00:30Z"))
        .expect("compare unchanged observation");
    let zero_growth = unchanged
        .comparison
        .as_ref()
        .expect("zero-byte comparison is present");
    assert_eq!(zero_growth.total_managed.delta_bytes, 0);
    assert!(zero_growth.total_managed.bytes_per_second.abs() < 1e-9);

    let exports = root.0.join("exports");
    fs::create_dir_all(&exports).expect("create exports directory");
    let payload = vec![b'x'; 600];
    fs::write(exports.join("growth-fixture.bin"), &payload).expect("write growth fixture");
    let grown = store
        .storage_growth(Some(&first.sample), time("2024-01-01T00:01:00Z"))
        .expect("compare grown observation");
    let growth = grown.comparison.as_ref().expect("growth comparison");
    assert_eq!(grown.sample.usage.exports_bytes, 600);
    assert_eq!(growth.exports.delta_bytes, 600);
    assert!((growth.exports.bytes_per_second - 10.0).abs() < 1e-9);
    assert_eq!(growth.total_managed.delta_bytes, 600);
    assert_eq!(growth.elapsed_nanoseconds, 60_000_000_000);

    fs::remove_file(exports.join("growth-fixture.bin")).expect("remove growth fixture");
    let reduction_observation = store
        .storage_growth(Some(&grown.sample), time("2024-01-01T00:02:00Z"))
        .expect("compare shrunk observation");
    let reduction_comparison = reduction_observation
        .comparison
        .as_ref()
        .expect("shrink comparison");
    assert_eq!(reduction_observation.sample.usage.exports_bytes, 0);
    assert_eq!(reduction_comparison.exports.delta_bytes, -600);
    assert!((reduction_comparison.exports.bytes_per_second + 10.0).abs() < 1e-9);
    assert_eq!(reduction_comparison.total_managed.delta_bytes, -600);

    let other_root = TempRoot::new("growth-other-scope");
    let other_store = Store::open(&other_root.0).expect("open other store");
    assert!(matches!(
        other_store.storage_growth(Some(&first.sample), time("2024-01-01T00:01:00Z")),
        Err(backcraft_contracts::LabError::Conflict(_))
    ));
    assert!(matches!(
        store.storage_growth(Some(&first.sample), start),
        Err(backcraft_contracts::LabError::InvalidConfig(_))
    ));
    assert!(matches!(
        store.storage_growth(Some(&first.sample), time("2023-12-31T23:59:59Z")),
        Err(backcraft_contracts::LabError::InvalidConfig(_))
    ));
}

#[test]
fn storage_growth_scope_digest_includes_the_managed_backup_namespace() {
    let root = TempRoot::new("growth-scope");
    let lexical_alias = PathBuf::from(format!("{}/.", root.0.display()));
    assert_eq!(
        fs::canonicalize(&root.0).expect("canonical root"),
        fs::canonicalize(&lexical_alias).expect("canonical lexical alias")
    );
    assert_ne!(
        managed_backup_root(&root.0).expect("original backup root"),
        managed_backup_root(&lexical_alias).expect("alias backup root")
    );
    assert_ne!(
        storage_scope_digest(&root.0).expect("original storage scope"),
        storage_scope_digest(&lexical_alias).expect("alias storage scope")
    );
}

#[test]
fn database_health_diagnostics_propagates_sql_failures() {
    let root = TempRoot::new("diag-sql-error");
    let store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute_batch("DROP TABLE run_ledger_chunks;")
        .expect("remove ledger catalog to simulate corruption");

    assert!(
        store.database_health_diagnostics().is_err(),
        "a failed ledger query must remain an error rather than a zero-valued diagnostic"
    );
}

#[test]
#[allow(clippy::too_many_lines)]
fn database_health_diagnostics_reports_sealed_ledger_compaction_headroom() {
    let root = TempRoot::new("diag-ledger");
    let store = Store::open(&root.0).expect("open store");

    let plan_id = PlanId::new("plan-diag").expect("plan ID");
    insert_plan(&store, &plan_id);

    // 1. DETAIL run (unsealed)
    insert_job(
        &store,
        "job-detail",
        time("2024-01-01T00:00:00Z"),
        "completed",
    );
    store
        .connection
        .execute(
            "INSERT INTO job_attempts(\
            id,job_id,attempt_number,input_digest,status,state_json,progress_stage,\
            committed_records,last_committed_event_seq,queued_at_ms\
         ) VALUES ('attempt-detail','job-detail',1,'digest-1','completed','{}','completed',0,0,0)",
            [],
        )
        .expect("insert attempt detail");
    store
        .connection
        .execute(
            "INSERT INTO runs(\
            id,job_id,attempt_id,plan_id,state,created_at_ms,\
            last_committed_event_seq,manifest_json,ledger_state\
         ) VALUES ('run-detail','job-detail','attempt-detail',?1,'completed',0,0,'{}','DETAIL')",
            params![plan_id.as_str()],
        )
        .expect("insert run detail");

    // 2. SEALED run with 2 chunks
    insert_job(
        &store,
        "job-sealed",
        time("2024-01-01T00:00:00Z"),
        "completed",
    );
    store
        .connection
        .execute(
            "INSERT INTO job_attempts(\
            id,job_id,attempt_number,input_digest,status,state_json,progress_stage,\
            committed_records,last_committed_event_seq,queued_at_ms\
         ) VALUES ('attempt-sealed','job-sealed',1,'digest-2','completed','{}','completed',0,0,0)",
            [],
        )
        .expect("insert attempt sealed");
    store
        .connection
        .execute(
            "INSERT INTO runs(\
            id,job_id,attempt_id,plan_id,state,created_at_ms,\
            last_committed_event_seq,manifest_json,ledger_state\
         ) VALUES ('run-sealed','job-sealed','attempt-sealed',?1,'completed',0,0,'{}','SEALED')",
            params![plan_id.as_str()],
        )
        .expect("insert run sealed");

    store
        .connection
        .execute(
            "INSERT INTO run_ledger_chunks(\
            run_id,chunk_index,event_seq_start,event_seq_end,event_count,\
            sha256,uncompressed_bytes,compressed_bytes,format_version,relative_path\
         ) VALUES ('run-sealed',0,1,500,500,'sha-chunk-0',10000,2000,'v1','run-sealed-chunk-0')",
            [],
        )
        .expect("insert chunk 0");
    store
        .connection
        .execute(
            "INSERT INTO run_ledger_chunks(\
            run_id,chunk_index,event_seq_start,event_seq_end,event_count,\
            sha256,uncompressed_bytes,compressed_bytes,format_version,relative_path\
         ) VALUES ('run-sealed',1,501,800,300,'sha-chunk-1',6000,1200,'v1','run-sealed-chunk-1')",
            [],
        )
        .expect("insert chunk 1");

    // 3. COMPACTED run with 1 chunk
    insert_job(
        &store,
        "job-compacted",
        time("2024-01-01T00:00:00Z"),
        "completed",
    );
    store.connection.execute(
        "INSERT INTO job_attempts(\
            id,job_id,attempt_number,input_digest,status,state_json,progress_stage,\
            committed_records,last_committed_event_seq,queued_at_ms\
         ) VALUES ('attempt-compacted','job-compacted',1,'digest-3','completed','{}','completed',0,0,0)",
        [],
    ).expect("insert attempt compacted");
    store.connection.execute(
        "INSERT INTO runs(\
            id,job_id,attempt_id,plan_id,state,created_at_ms,\
            last_committed_event_seq,manifest_json,ledger_state\
         ) VALUES ('run-compacted','job-compacted','attempt-compacted',?1,'completed',0,0,'{}','COMPACTED')",
        params![plan_id.as_str()],
    ).expect("insert run compacted");

    store.connection.execute(
        "INSERT INTO run_ledger_chunks(\
            run_id,chunk_index,event_seq_start,event_seq_end,event_count,\
            sha256,uncompressed_bytes,compressed_bytes,format_version,relative_path\
         ) VALUES ('run-compacted',0,1,1000,1000,'sha-chunk-c0',20000,4000,'v1','run-compacted-chunk-0')",
        [],
    ).expect("insert compacted chunk");

    let diag = store
        .database_health_diagnostics()
        .expect("run health diagnostics");
    let ledger = diag.ledger_health;

    // Verify run state partitioning
    assert_eq!(ledger.runs_detail_count, 1, "runs_detail_count");
    assert_eq!(ledger.runs_sealed_count, 1, "runs_sealed_count");
    assert_eq!(ledger.runs_compacted_count, 1, "runs_compacted_count");
    assert_eq!(ledger.uncompacted_sealed_runs, 1, "uncompacted_sealed_runs");

    // Verify total chunk counts and byte aggregates across all runs
    assert_eq!(
        ledger.sealed_chunk_files_count, 3,
        "sealed_chunk_files_count (2 sealed + 1 compacted)"
    );
    assert_eq!(
        ledger.sealed_chunk_total_bytes, 7200,
        "sealed_chunk_total_bytes (2000 + 1200 + 4000)"
    );
    assert_eq!(
        ledger.sealed_chunk_uncompressed_bytes, 36000,
        "sealed_chunk_uncompressed_bytes (10000 + 6000 + 20000)"
    );

    // Verify reclaimable headroom: only SEALED runs qualify (COMPACTED are already reclaimed)
    assert_eq!(
        ledger.reclaimable_detail_rows, 800,
        "reclaimable_detail_rows (500 + 300 from run-sealed)"
    );
    assert_eq!(
        ledger.reclaimable_estimated_bytes, 16000,
        "reclaimable_estimated_bytes (10000 + 6000 from run-sealed)"
    );
}

#[test]
fn prune_releases_an_unreferenced_datasets_candle() {
    let root = TempRoot::new("prune-unreferenced-dataset-candle");
    let mut store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute(
            "INSERT INTO collections(request_id,normalized_request_digest,request_json) VALUES ('req-ds-old',?1,'{}')",
            [ContentHash::of_bytes(b"req-ds-old").as_str()],
        )
        .expect("insert collection");
    store
        .connection
        .execute(
            "INSERT INTO candle_observations(id,market,interval,open_time_ms,close_time_ms,open_decimal,high_decimal,low_decimal,close_decimal,volume_decimal,quote_turnover_decimal,completed,content_digest,observation_json) VALUES ('obs-unreferenced','KRW-BTC','m5',0,300000,'1','1','1','1','1','1',1,?1,'{}')",
            [ContentHash::of_bytes(b"obs-unreferenced").as_str()],
        )
        .expect("insert observation");
    store
        .connection
        .execute(
            "INSERT INTO datasets(id,request_id,normalized_request_digest,schema_version,status,coverage_start_ms,coverage_end_ms,row_count,normalizer_version,gap_policy,semantic_digest,provenance_digest,origin,manifest_json) VALUES ('dataset-old','req-ds-old',?1,'1.0','READY',0,300000,1,'v1','strict',?1,?1,'EXCHANGE_OBSERVED','{\"request\":{\"request_id\":\"req-ds-old\"}}')",
            [ContentHash::of_bytes(b"dataset-old").as_str()],
        )
        .expect("insert dataset");
    store
        .connection
        .execute(
            "INSERT INTO dataset_members(dataset_id,observation_id,position) VALUES ('dataset-old','obs-unreferenced',0)",
            [],
        )
        .expect("link dataset member");

    let outcome = store
        .prune_unreferenced_storage("datasets", 0, false)
        .expect("prune unreferenced datasets");
    assert_eq!(outcome.deleted_datasets, 1);

    let obs_remaining: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM candle_observations WHERE id='obs-unreferenced'",
            [],
            |row| row.get(0),
        )
        .expect("count observations");
    let col_remaining: i64 = store
        .connection
        .query_row(
            "SELECT COUNT(*) FROM collections WHERE request_id='req-ds-old'",
            [],
            |row| row.get(0),
        )
        .expect("count collections");
    assert_eq!(obs_remaining, 0);
    assert_eq!(col_remaining, 0);
}

#[test]
fn prune_keeps_referenced_candles() {
    let root = TempRoot::new("prune-keeps-referenced-candles");
    let mut store = Store::open(&root.0).expect("open store");
    store
        .connection
        .execute(
            "INSERT INTO collections(request_id,normalized_request_digest,request_json) VALUES ('req-ds-ref',?1,'{}')",
            [ContentHash::of_bytes(b"req-ds-ref").as_str()],
        )
        .expect("insert collection");
    for (id, market) in [
        ("obs-paper-ref", "KRW-BTC"),
        ("obs-cursor-anchor", "KRW-ETH"),
    ] {
        store
            .connection
            .execute(
                "INSERT INTO candle_observations(id,market,interval,open_time_ms,close_time_ms,open_decimal,high_decimal,low_decimal,close_decimal,volume_decimal,quote_turnover_decimal,completed,content_digest,observation_json) VALUES (?1,?2,'m5',0,300000,'1','1','1','1','1','1',1,?3,'{}')",
                params![id, market, ContentHash::of_bytes(id.as_bytes()).as_str()],
            )
            .expect("insert observation");
    }
    store
        .connection
        .execute(
            "INSERT INTO datasets(id,request_id,normalized_request_digest,schema_version,status,coverage_start_ms,coverage_end_ms,row_count,normalizer_version,gap_policy,semantic_digest,provenance_digest,origin,manifest_json) VALUES ('dataset-ref','req-ds-ref',?1,'1.0','READY',0,300000,2,'v1','strict',?1,?1,'EXCHANGE_OBSERVED','{\"request\":{\"request_id\":\"req-ds-ref\"}}')",
            [ContentHash::of_bytes(b"dataset-ref").as_str()],
        )
        .expect("insert dataset");
    store
        .connection
        .execute(
            "INSERT INTO dataset_members(dataset_id,observation_id,position) VALUES ('dataset-ref','obs-paper-ref',0),('dataset-ref','obs-cursor-anchor',1)",
            [],
        )
        .expect("link dataset members");
    store
        .connection
        .execute(
            "INSERT INTO policies(policy_id,family,origin,created_at_ms,head_revision_id,revision_count,name) VALUES ('pol-ref','OTHER','USER',0,'rev-ref',1,'pol-ref')",
            [],
        )
        .expect("insert policy");
    store
        .connection
        .execute(
            "INSERT INTO policy_revisions(policy_id,revision_id,revision_number,parent_revision_id,request_id,request_digest,definition_digest,created_at_ms,name,definition_json) VALUES ('pol-ref','rev-ref',1,NULL,'req-pol-ref',?1,?1,0,'pol-ref','{}')",
            [ContentHash::of_bytes(b"pol-ref").as_str()],
        )
        .expect("insert revision");
    store
        .connection
        .execute(
            "INSERT INTO paper_sessions(session_id,origin_request_id,state,sequence,schema_version,engine_version,policy_id,policy_revision_id,policy_ref_json,decision_interval,execution_resolution,latency_ms,execution_json,markets_json,created_at_utc,started_at_utc,paused_at_utc,stopped_at_utc,last_evaluated_at_utc,event_count,recovery_reason,view_json) VALUES ('paper-live-ref','req-paper-live-ref','RUNNING',1,'v1','v1','pol-ref','rev-ref','{}','m5','m5',0,'{}','[\"KRW-BTC\"]','2024-01-01T00:00:00Z','2024-01-01T00:00:00Z',NULL,NULL,NULL,1,NULL,'{}')",
            [],
        )
        .expect("insert paper session");
    store
        .connection
        .execute(
            "INSERT INTO paper_session_events(session_id,sequence,market,kind,occurred_at_utc,event_json) VALUES ('paper-live-ref',1,'KRW-BTC','CANDLE_PROCESSED','2024-01-01T00:05:00Z','{\"candle\":{\"observation_id\":\"obs-paper-ref\"}}')",
            [],
        )
        .expect("insert paper event");
    store
        .connection
        .execute(
            "INSERT INTO provider_feed_recovery_cursors(market,interval,accepted_anchor_json,last_recovered_tip_json,next_page_to_ms,pages_scanned,rows_scanned,target_count,pending_absence_confirmation,started_at_ms,updated_at_ms) VALUES ('KRW-ETH','m5','{\"observation_id\":\"obs-cursor-anchor\"}',NULL,NULL,1,1,10,0,1000,1000)",
            [],
        )
        .expect("insert recovery cursor");

    let outcome = store
        .prune_unreferenced_storage("datasets", 0, false)
        .expect("prune unreferenced datasets");
    assert_eq!(outcome.deleted_datasets, 1);

    for id in ["obs-paper-ref", "obs-cursor-anchor"] {
        let count: i64 = store
            .connection
            .query_row(
                "SELECT COUNT(*) FROM candle_observations WHERE id=?1",
                [id],
                |row| row.get(0),
            )
            .expect("count retained observation");
        assert_eq!(count, 1, "referenced candle {id} must survive prune");
    }
}
