//! Alexandria debrief receipt matching for single-session and composite receipts.

use super::{AccountReceiptMatchContext, ReceiptMatchOutcome, push_reason};
use backcraft_contracts::{
    AlexandriaDebriefReceipt, AlexandriaSessionDigest,
    AutomationDailyDebriefUnavailableReason as Unavailable, AutomationSessionId,
    AutomationSessionMode, ContentHash, DebriefSourceDigestVersion, LabError, UtcTimestamp,
};

fn session_digests_match_exact(
    actual: &[AlexandriaSessionDigest],
    expected: &[AlexandriaSessionDigest],
) -> bool {
    actual.len() == expected.len()
        && actual.iter().zip(expected.iter()).all(|(left, right)| {
            left.session_id == right.session_id
                && left.source_digest == right.source_digest
                && left
                    .source_digest_version
                    .is_none_or(|ver| right.source_digest_version.is_none_or(|exp| ver == exp))
        })
}

fn session_ids_match_exact(
    actual: &[AlexandriaSessionDigest],
    expected: &[AlexandriaSessionDigest],
) -> bool {
    actual.len() == expected.len()
        && actual
            .iter()
            .zip(expected.iter())
            .all(|(left, right)| left.session_id == right.session_id)
}

#[expect(
    clippy::too_many_arguments,
    reason = "single-session receipt matcher enforces scope, multi-session non-masking, pre-v31 boundary, and late-fill supersession"
)]
pub(super) fn match_single_session_alexandria_receipt(
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
    session_id: &AutomationSessionId,
    mode: AutomationSessionMode,
    account_identity: &str,
    kst_date: &str,
    logical_key: &str,
    source_digest: &ContentHash,
    source_digest_version: DebriefSourceDigestVersion,
    legacy_pre_v31_digest: Option<&ContentHash>,
    late_received_fill_count: u64,
    latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    account_context: Option<AccountReceiptMatchContext<'_>>,
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<ReceiptMatchOutcome, LabError> {
    let Some(receipt) = alexandria_receipt else {
        push_reason(
            unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        return Ok(ReceiptMatchOutcome::unconfirmed());
    };
    receipt.validate()?;
    let scope_matches = receipt.mode == mode
        && receipt.account_identity == account_identity
        && receipt.kst_date == kst_date
        && receipt.logical_key == logical_key;
    if !scope_matches {
        push_reason(
            unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        return Ok(ReceiptMatchOutcome::unconfirmed());
    }

    let mut partial_coverage = false;
    let exact_match = if !receipt.session_digests.is_empty() {
        let covers_self = receipt.session_digests.iter().any(|entry| {
            entry.session_id == *session_id
                && entry.source_digest == *source_digest
                && entry
                    .source_digest_version
                    .is_none_or(|ver| ver == source_digest_version)
        });
        if let Some(ctx) = account_context {
            let covers_all =
                session_digests_match_exact(&receipt.session_digests, ctx.account_session_digests);
            if !session_ids_match_exact(&receipt.session_digests, ctx.account_session_digests) {
                partial_coverage = true;
            }
            covers_self
                && covers_all
                && receipt.source_digest == *ctx.account_settlement_digest
                && receipt
                    .source_digest_version
                    .is_none_or(|ver| ver == DebriefSourceDigestVersion::AccountCompositeV1)
        } else {
            covers_self
        }
    } else if let Some(ctx) = account_context
        && ctx.account_session_digests.len() > 1
    {
        partial_coverage = true;
        false
    } else {
        receipt.source_digest == *source_digest
            && receipt
                .source_digest_version
                .is_none_or(|ver| ver == source_digest_version)
    };

    if exact_match {
        return Ok(ReceiptMatchOutcome {
            matched: Some(receipt.clone()),
            amendment_required: false,
            prior_verified_source_digest: None,
            superseded_receipt: None,
        });
    }

    let is_pre_v31 = legacy_pre_v31_digest.is_some_and(|legacy| {
        receipt.source_digest == *legacy
            || receipt
                .session_digests
                .iter()
                .any(|entry| entry.session_id == *session_id && entry.source_digest == *legacy)
    });
    if is_pre_v31 {
        push_reason(
            unavailable_reasons,
            Unavailable::AlexandriaReceiptPreV31DigestBoundary,
        );
    }
    if partial_coverage {
        push_reason(
            unavailable_reasons,
            Unavailable::AlexandriaReceiptPartialSessionCoverage,
        );
    }
    push_reason(
        unavailable_reasons,
        Unavailable::NoMatchingAlexandriaReceipt,
    );

    let amendment_required = !is_pre_v31
        && !partial_coverage
        && late_received_fill_count > 0
        && latest_late_fill_recorded_at_utc
            .is_some_and(|late_at| late_at > receipt.observed_at_utc);
    Ok(ReceiptMatchOutcome {
        matched: None,
        amendment_required,
        prior_verified_source_digest: amendment_required.then(|| receipt.source_digest.clone()),
        superseded_receipt: amendment_required.then(|| receipt.clone()),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "composite receipt matcher enforces full multi-session coverage, pre-v31 boundary detection, and late-fill amendment tracking"
)]
pub(super) fn match_composite_alexandria_receipt(
    alexandria_receipt: Option<&AlexandriaDebriefReceipt>,
    mode: AutomationSessionMode,
    account_identity: &str,
    kst_date: &str,
    logical_key: &str,
    source_digest: &ContentHash,
    session_digests: &[AlexandriaSessionDigest],
    legacy_session_digests: Option<&[AlexandriaSessionDigest]>,
    legacy_composite_digest: Option<&ContentHash>,
    late_received_fill_count: u64,
    latest_late_fill_recorded_at_utc: Option<UtcTimestamp>,
    unavailable_reasons: &mut Vec<Unavailable>,
) -> Result<ReceiptMatchOutcome, LabError> {
    let Some(receipt) = alexandria_receipt else {
        push_reason(
            unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        return Ok(ReceiptMatchOutcome::unconfirmed());
    };
    receipt.validate()?;
    let scope_matches = receipt.mode == mode
        && receipt.account_identity == account_identity
        && receipt.kst_date == kst_date
        && receipt.logical_key == logical_key;
    if !scope_matches {
        push_reason(
            unavailable_reasons,
            Unavailable::NoMatchingAlexandriaReceipt,
        );
        return Ok(ReceiptMatchOutcome::unconfirmed());
    }

    let exact_composite = receipt.source_digest == *source_digest
        && session_digests_match_exact(&receipt.session_digests, session_digests)
        && receipt
            .source_digest_version
            .is_none_or(|ver| ver == DebriefSourceDigestVersion::AccountCompositeV1);
    if exact_composite {
        return Ok(ReceiptMatchOutcome {
            matched: Some(receipt.clone()),
            amendment_required: false,
            prior_verified_source_digest: None,
            superseded_receipt: None,
        });
    }

    let is_pre_v31 = legacy_composite_digest.is_some_and(|legacy| receipt.source_digest == *legacy)
        || legacy_session_digests.is_some_and(|legacy_sessions| {
            legacy_sessions
                .iter()
                .zip(session_digests.iter())
                .any(|(legacy, current)| {
                    legacy.source_digest != current.source_digest
                        && (receipt.source_digest == legacy.source_digest
                            || receipt.session_digests.iter().any(|entry| {
                                entry.session_id == legacy.session_id
                                    && entry.source_digest == legacy.source_digest
                            }))
                })
        });
    let partial_coverage = !session_ids_match_exact(&receipt.session_digests, session_digests)
        && !session_digests.is_empty();
    if is_pre_v31 {
        push_reason(
            unavailable_reasons,
            Unavailable::AlexandriaReceiptPreV31DigestBoundary,
        );
    }
    if partial_coverage {
        push_reason(
            unavailable_reasons,
            Unavailable::AlexandriaReceiptPartialSessionCoverage,
        );
    }
    push_reason(
        unavailable_reasons,
        Unavailable::NoMatchingAlexandriaReceipt,
    );

    let amendment_required = !is_pre_v31
        && !partial_coverage
        && late_received_fill_count > 0
        && latest_late_fill_recorded_at_utc
            .is_some_and(|late_at| late_at > receipt.observed_at_utc);
    Ok(ReceiptMatchOutcome {
        matched: None,
        amendment_required,
        prior_verified_source_digest: amendment_required.then(|| receipt.source_digest.clone()),
        superseded_receipt: amendment_required.then(|| receipt.clone()),
    })
}
