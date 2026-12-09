//! Bounded service adapter for deterministic PAPER shadow evaluation.

use crate::contracts::{LabError, PaperShadowReport, PaperShadowRequest};
use crate::jobs::JobService;

/// Evaluate a frozen candidate against one sequence-fenced persisted PAPER snapshot.
///
/// Context loading, candidate source planning, saved observation reads and CPU work all use the
/// existing saved-review budget and blocking worker. The second read rechecks the same sequence
/// fence, so no data can advance between planning and evaluation unnoticed.
/// This adapter cannot submit, cancel, reconcile, or promote orders or policies.
///
/// # Errors
/// Rejects stale or corrupt PAPER snapshots, missing frozen policies, resource overages,
/// causal data gaps, and stopped service capacity.
pub(crate) async fn evaluate(
    service: &JobService,
    request: PaperShadowRequest,
) -> Result<PaperShadowReport, LabError> {
    request.validate()?;
    let plan = service
        .bounded_saved_review(
            "paper_shadow_context",
            move |store| store.paper_shadow_context(&request),
            backcraft_paper::paper::shadow::prepare,
        )
        .await?;
    service
        .bounded_saved_review(
            "paper_shadow_observations",
            move |store| store.paper_shadow_observations(plan),
            backcraft_paper::paper::shadow::evaluate,
        )
        .await
}
