//! Bounded per-indicator source provenance and its rolling content digest.

use backcraft_contracts::policy::{PolicySourceCaptureOrigin, PolicySourceObservationRef};
use backcraft_contracts::{CandleObservation, ContentHash, LabError, ObservationId, UtcTimestamp};
use serde::{Deserialize, Serialize};

const POLICY_SOURCE_PROVENANCE_REF_LIMIT: usize = 8;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct SourceProvenanceState {
    pub(super) capture_origin: PolicySourceCaptureOrigin,
    pub(super) capture_anchor: Option<PolicySourceObservationRef>,
    pub(super) captured_count: u64,
    pub(super) recent_refs: Vec<PolicySourceObservationRef>,
    pub(super) rolling_digest: Option<ContentHash>,
}

#[derive(Serialize)]
struct SourceDigestStep<'a> {
    version: &'static str,
    previous: Option<&'a ContentHash>,
    observation_id: &'a ObservationId,
    content_digest: &'a ContentHash,
    open_time: UtcTimestamp,
    close_time: UtcTimestamp,
}

/// Recompute the evaluator's rolling source digest from an ordered sequence of
/// captured observation references.
///
/// # Errors
/// Propagates serialization failures from the canonical content hash.
pub fn policy_source_provenance_digest(
    observations: &[PolicySourceObservationRef],
) -> Result<Option<ContentHash>, LabError> {
    let mut digest = None;
    for observation in observations {
        digest = Some(source_provenance_digest_step(digest.as_ref(), observation)?);
    }
    Ok(digest)
}

fn source_provenance_digest_step(
    previous: Option<&ContentHash>,
    observation: &PolicySourceObservationRef,
) -> Result<ContentHash, LabError> {
    ContentHash::of_value(&SourceDigestStep {
        version: "policy-source-provenance-v1",
        previous,
        observation_id: &observation.observation_id,
        content_digest: &observation.content_digest,
        open_time: observation.open_time,
        close_time: observation.close_time,
    })
}

impl SourceProvenanceState {
    pub(super) fn captured_from_evaluator_start() -> Self {
        Self {
            capture_origin: PolicySourceCaptureOrigin::CapturedFromEvaluatorStart,
            capture_anchor: None,
            captured_count: 0,
            recent_refs: Vec::new(),
            rolling_digest: None,
        }
    }

    pub(super) fn not_captured() -> Self {
        Self {
            capture_origin: PolicySourceCaptureOrigin::NotCaptured,
            capture_anchor: None,
            captured_count: 0,
            recent_refs: Vec::new(),
            rolling_digest: None,
        }
    }

    pub(super) fn record(&mut self, observation: &CandleObservation) -> Result<(), LabError> {
        let reference = PolicySourceObservationRef {
            observation_id: observation.id.clone(),
            content_digest: observation.content_digest.clone(),
            open_time: observation.candle.open_time_utc,
            close_time: observation.candle.close_time_utc,
        };
        let captured_count = self.captured_count.checked_add(1).ok_or_else(|| {
            LabError::ResourceLimit("policy source provenance count overflow".into())
        })?;
        let rolling_digest =
            source_provenance_digest_step(self.rolling_digest.as_ref(), &reference)?;

        if self.capture_anchor.is_none() {
            self.capture_anchor = Some(reference.clone());
        }
        if self.recent_refs.len() == POLICY_SOURCE_PROVENANCE_REF_LIMIT {
            self.recent_refs.remove(0);
        }
        self.recent_refs.push(reference);
        self.captured_count = captured_count;
        self.rolling_digest = Some(rolling_digest);
        Ok(())
    }
}
