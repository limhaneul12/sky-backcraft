//! Fixtures shared by the storage tests and by the runtime tests above storage
//! that need real stored datasets and plans.

#![expect(
    clippy::expect_used,
    clippy::missing_panics_doc,
    reason = "test fixtures fail loudly on malformed literals"
)]

use super::{PreparedDatasetPublication, RawObjectInput, Store, insert_dataset_rows};
use backcraft_contracts::{
    ContentHash, DatasetId, DatasetSnapshot, PlanId, RunBundle, dataset_digests, dataset_id,
    experiment_config_digest,
};

/// Replace the symbolic raw refs of a reporting fixture with real immutable
/// files, then recompute the dataset and plan content identities from them.
///
/// Reporting fixtures use symbolic raw refs. Storage admission instead needs
/// real immutable files and their corresponding dataset/plan content identities.
pub fn materialize_storage_fixture_inputs(store: &Store, bundle: &mut RunBundle) {
    #[derive(serde::Serialize)]
    struct Input<'a> {
        config_digest: &'a ContentHash,
        dataset_digests: &'a [(DatasetId, ContentHash)],
    }
    for dataset in &mut bundle.datasets {
        let mut raw_ids = std::collections::BTreeMap::new();
        for raw in &mut dataset.manifest.raw_objects {
            let old_id = raw.id.clone();
            let published = store
                .publish_raw(RawObjectInput {
                    source_url: raw.source_url.clone(),
                    fetched_at: raw.fetched_at,
                    persisted_at: raw.persisted_at,
                    http_status: raw.http_status,
                    remaining_req: raw.remaining_req.clone(),
                    origin: raw.origin,
                    body: format!("SYNTHETIC_TEST_ONLY {old_id}").into_bytes(),
                })
                .expect("publish real immutable fixture raw");
            raw_ids.insert(old_id, published.object.id.clone());
            *raw = published.object;
        }
        for observation in &mut dataset.observations {
            for raw_id in &mut observation.raw_object_ids {
                *raw_id = raw_ids.get(raw_id).expect("fixture raw reference").clone();
            }
        }
        for issue in &mut dataset.manifest.quality_issues {
            for raw_id in &mut issue.raw_object_ids {
                *raw_id = raw_ids
                    .get(raw_id)
                    .expect("fixture issue reference")
                    .clone();
            }
        }
        let digests = dataset_digests(dataset).expect("materialized dataset digests");
        dataset.manifest.id = dataset_id(&digests);
        dataset.manifest.semantic_digest = digests.semantic;
        dataset.manifest.provenance_digest = digests.provenance;
    }
    bundle.plan.spec.dataset_ids = bundle
        .datasets
        .iter()
        .map(|d| d.manifest.id.clone())
        .collect();
    bundle.plan.dataset_digests = bundle
        .datasets
        .iter()
        .map(|d| (d.manifest.id.clone(), d.manifest.semantic_digest.clone()))
        .collect();
    bundle.plan.config_digest =
        experiment_config_digest(&bundle.plan.spec, &bundle.plan.policy_revisions)
            .expect("materialized config digest");
    bundle.plan.input_digest = ContentHash::of_value(&Input {
        config_digest: &bundle.plan.config_digest,
        dataset_digests: &bundle.plan.dataset_digests,
    })
    .expect("materialized input digest");
    bundle.plan.id = PlanId::from_seed(bundle.plan.input_digest.as_str());
    seed_fixture_policy_revisions(store, &bundle.plan.policy_revisions);
}

/// Insert synthetic frozen policy revisions directly into `policies` and
/// `policy_revisions` so plans referencing them pass foreign-key and revision
/// checks without depending on seeded built-in policies.
pub fn seed_fixture_policy_revisions(
    store: &Store,
    revisions: &[backcraft_contracts::FrozenPolicyRevision],
) {
    for revision in revisions {
        let family = serde_json::to_string(&revision.family)
            .expect("serialize fixture policy family")
            .trim_matches('"')
            .to_owned();
        let origin = serde_json::to_string(&revision.origin)
            .expect("serialize fixture policy origin")
            .trim_matches('"')
            .to_owned();
        let definition_json = serde_json::to_string(&revision.definition)
            .expect("serialize fixture policy definition");
        let request_id = format!(
            "fixture-policy-req-{}",
            ContentHash::of_bytes(
                format!(
                    "{}:{}",
                    revision.reference.policy_id.as_str(),
                    revision.reference.revision_id.as_str()
                )
                .as_bytes()
            )
            .as_str()
        );
        store
            .connection
            .execute(
                "INSERT OR IGNORE INTO policies(\
                 policy_id,family,origin,created_at_ms,head_revision_id,revision_count,name\
                 ) VALUES (?1,?2,?3,0,?4,?5,?6)",
                rusqlite::params![
                    revision.reference.policy_id.as_str(),
                    family,
                    origin,
                    revision.reference.revision_id.as_str(),
                    i64::from(revision.revision_number),
                    revision.definition.name.as_str(),
                ],
            )
            .expect("insert fixture policy header");
        store
            .connection
            .execute(
                "INSERT OR IGNORE INTO policy_revisions(\
                 policy_id,revision_id,revision_number,parent_revision_id,request_id,\
                 request_digest,definition_digest,created_at_ms,name,definition_json\
                 ) VALUES (?1,?2,?3,?4,?5,?6,?7,0,?8,?9)",
                rusqlite::params![
                    revision.reference.policy_id.as_str(),
                    revision.reference.revision_id.as_str(),
                    i64::from(revision.revision_number),
                    revision
                        .parent_revision_id
                        .as_ref()
                        .map(backcraft_contracts::PolicyRevisionId::as_str),
                    request_id,
                    revision.reference.definition_digest.as_str(),
                    revision.reference.definition_digest.as_str(),
                    revision.definition.name.as_str(),
                    definition_json,
                ],
            )
            .expect("insert fixture policy revision");
    }
}

/// Register a materialized fixture dataset's collection and persist its rows
/// directly, without a provider call.
pub fn seed_fixture_dataset(store: &mut Store, dataset: &DatasetSnapshot) {
    store
        .begin_collection(&dataset.manifest.request)
        .expect("register fixture collection");
    let prepared = PreparedDatasetPublication {
        digests: dataset_digests(dataset).expect("fixture dataset digests"),
    };
    let transaction = store.connection.transaction().expect("dataset transaction");
    insert_dataset_rows(&transaction, dataset, &prepared).expect("persist fixture dataset");
    transaction.commit().expect("commit fixture dataset");
}

/// Register a matching LIVE strategy adoption approval for a `Start` write in tests
/// so default-closed `ENFORCE_LIVE_APPROVAL` starts succeed without boilerplate.
///
/// # Errors
/// Reports malformed test inputs or storage failures.
pub fn register_matching_live_approval_for_test(
    store: &mut Store,
    account_identity: &str,
    policy: &backcraft_contracts::FrozenPolicyRevision,
    start: &backcraft_contracts::AutomationSessionWrite,
    now: backcraft_contracts::UtcTimestamp,
) -> Result<backcraft_contracts::AutomationApprovalId, backcraft_contracts::LabError> {
    let backcraft_contracts::AutomationSessionWrite::Start {
        request_id,
        market,
        decision_interval,
        risk,
        ..
    } = start
    else {
        return Err(backcraft_contracts::LabError::InvalidConfig(
            "register_matching_live_approval_for_test requires a Start write".into(),
        ));
    };
    let whole_now = backcraft_contracts::UtcTimestamp(
        chrono::DateTime::from_timestamp(now.0.timestamp(), 0).ok_or_else(|| {
            backcraft_contracts::LabError::Internal("whole-second test timestamp".into())
        })?,
    );
    let warmup_usize = policy
        .definition
        .decision_warmup_bars_for_market(market, *decision_interval)?;
    let warmup_bars = u32::try_from(warmup_usize)
        .map_err(|_| backcraft_contracts::LabError::ResourceLimit("warmup_bars overflow".into()))?;
    let seed = format!(
        "test-live-approval:{}:{}:{}",
        account_identity,
        market.code(),
        request_id.as_str()
    );
    let approval_id = backcraft_contracts::AutomationApprovalId::from_seed(&seed);
    if store.automation_get_approval(&approval_id)?.is_some() {
        return Ok(approval_id);
    }
    let req_hash = ContentHash::of_bytes(seed.as_bytes());
    let approval = backcraft_contracts::AutomationAdoptionApprovalInput {
        approval_id: approval_id.clone(),
        account_identity: account_identity.to_owned(),
        mode: backcraft_contracts::AutomationSessionMode::Live,
        policy_ref: policy.reference.clone(),
        dataset_id: DatasetId::from_seed("test-live-approval-dataset"),
        dataset_semantic_digest: ContentHash::of_bytes(b"test-live-approval-dataset"),
        market: market.clone(),
        decision_interval: *decision_interval,
        cost_assumptions_digest: ContentHash::of_bytes(b"test-live-approval-costs"),
        fee_bps: 5,
        slippage_bps: 5,
        approved_capital_krw: backcraft_contracts::QuoteAmount::new(rust_decimal::Decimal::from(
            100_000,
        ))?,
        warmup_bars,
        approved_active_from: None,
        approved_active_until: None,
        hard_stop_loss_bps: risk.hard_stop_loss_bps,
        reentry_cooldown_bars: risk.reentry_cooldown_bars,
        approved_risk: risk.clone(),
        acceptance_criteria_digest: ContentHash::of_bytes(b"test-live-approval-criteria"),
        criteria_frozen_at_utc: backcraft_contracts::UtcTimestamp(
            whole_now.0 - chrono::Duration::days(2),
        ),
        evaluation_completed_at_utc: backcraft_contracts::UtcTimestamp(
            whole_now.0 - chrono::Duration::days(1),
        ),
        in_sample_run_id: backcraft_contracts::RunId::from_seed("test-live-approval-is-run"),
        out_of_sample_run_id: None,
        research_suite_id: None,
        paper_session_id: None,
        valid_from_utc: backcraft_contracts::UtcTimestamp(whole_now.0 - chrono::Duration::days(1)),
        valid_until_utc: backcraft_contracts::UtcTimestamp(
            whole_now.0 + chrono::Duration::days(30),
        ),
        review_note: Some("test fixture live approval".into()),
    };
    store.automation_adoption_write(
        &backcraft_contracts::AutomationAdoptionWrite::RegisterApproval {
            request_id: backcraft_contracts::RequestId::new(format!(
                "test-reg-appr-{}",
                &req_hash.as_str()[..16]
            ))?,
            approval: Box::new(approval),
            require_local_evidence: false,
        },
        whole_now,
    )?;
    Ok(approval_id)
}

#[cfg(test)]
static TEMP_ROOT_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A fresh `sky-backcraft-<label>-…` directory under the system temp dir,
/// removed on drop, so a panicking test still cleans up.
#[cfg(test)]
pub(crate) struct TempRoot(pub(crate) std::path::PathBuf);

#[cfg(test)]
impl TempRoot {
    pub(crate) fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-{label}-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock after Unix epoch")
                .as_nanos(),
            TEMP_ROOT_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir(&path).expect("create isolated test root");
        Self(path)
    }
}

#[cfg(test)]
impl AsRef<std::path::Path> for TempRoot {
    fn as_ref(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

/// Parse an RFC 3339 fixture instant.
#[cfg(test)]
pub(crate) fn time(text: &str) -> backcraft_contracts::UtcTimestamp {
    backcraft_contracts::UtcTimestamp::parse_rfc3339(text).expect("valid fixture time")
}

/// Create and persist a canonical always-long `RULES` policy in `store` for tests.
///
/// # Errors
/// Reports policy validation or SQLite persistence failures.
pub fn create_always_long_policy_in_store(
    store: &mut Store,
    seed: &str,
    now: backcraft_contracts::UtcTimestamp,
) -> Result<backcraft_contracts::PolicyRevision, backcraft_contracts::LabError> {
    let frozen = backcraft_engine::engine::test_support::always_long_policy(seed);
    store.write_policy(
        &backcraft_contracts::PolicyWrite::Create {
            request_id: backcraft_contracts::RequestId::from_seed(&format!("create:{seed}")),
            definition: frozen.definition,
        },
        now,
    )
}
