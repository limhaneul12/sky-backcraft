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
        evidence_digest: &'a Option<ContentHash>,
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
        evidence_digest: &bundle.plan.evidence_digest,
    })
    .expect("materialized input digest");
    bundle.plan.id = PlanId::from_seed(bundle.plan.input_digest.as_str());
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
    insert_dataset_rows(&transaction, dataset, &prepared, None).expect("persist fixture dataset");
    transaction.commit().expect("commit fixture dataset");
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
