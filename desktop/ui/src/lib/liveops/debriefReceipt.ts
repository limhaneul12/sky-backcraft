import type { AlexandriaDebriefReceipt, AutomationDailyDebrief } from '@/lib/contracts';

const SERVER_RECEIPT_FAIL_CLOSED_REASONS = new Set([
  'ALEXANDRIA_RECEIPT_PARTIAL_SESSION_COVERAGE',
  'ALEXANDRIA_RECEIPT_PRE_V31_DIGEST_BOUNDARY',
]);

/**
 * True only when `receipt` proves Alexandria storage for the exact displayed debrief snapshot.
 *
 * Scope fields (`kst_date`, `account_identity`, `mode`) must be valid, non-empty, and identical.
 * For legacy single-session receipts (absent/empty `session_digests`), `receipt.source_digest`
 * must equal `debrief.source_digest`. For composite multi-session receipts (non-empty
 * `session_digests`), `session_digests` must be well-formed with unique session IDs and bind
 * `(debrief.session_id, debrief.source_digest)` explicitly so another session's receipt can
 * never mask the selected session.
 */
export function matchesDebriefReceipt(
  debrief: AutomationDailyDebrief,
  receipt: AlexandriaDebriefReceipt | null | undefined,
): receipt is AlexandriaDebriefReceipt {
  if (
    receipt == null ||
    typeof debrief.session_id !== 'string' ||
    debrief.session_id.length === 0 ||
    typeof debrief.kst_date !== 'string' ||
    debrief.kst_date.length === 0 ||
    typeof debrief.account_identity !== 'string' ||
    debrief.account_identity.length === 0 ||
    (debrief.mode !== 'LIVE' && debrief.mode !== 'MOCK') ||
    typeof debrief.source_digest !== 'string' ||
    debrief.source_digest.length === 0 ||
    typeof receipt.source_digest !== 'string' ||
    receipt.source_digest.length === 0 ||
    receipt.kst_date !== debrief.kst_date ||
    receipt.account_identity !== debrief.account_identity ||
    receipt.mode !== debrief.mode
  ) {
    return false;
  }

  const sessionDigests = receipt.session_digests;
  if (Array.isArray(sessionDigests) && sessionDigests.length > 0) {
    const seen = new Set<string>();
    let bindsSelectedSession = false;
    for (const entry of sessionDigests) {
      if (
        entry == null ||
        typeof entry.session_id !== 'string' ||
        entry.session_id.length === 0 ||
        typeof entry.source_digest !== 'string' ||
        entry.source_digest.length === 0 ||
        seen.has(entry.session_id)
      ) {
        return false;
      }
      seen.add(entry.session_id);
      if (
        entry.session_id === debrief.session_id &&
        entry.source_digest === debrief.source_digest
      ) {
        bindsSelectedSession = true;
      }
    }
    return bindsSelectedSession;
  }

  return receipt.source_digest === debrief.source_digest;
}

/**
 * Return the Alexandria receipt that matches the displayed `debrief`, or `null` when `debrief`
 * is absent, the server explicitly failed closed on partial session coverage or the pre-0031
 * digest boundary, or no candidate receipt matches.
 */
export function selectMatchingDebriefReceipt(
  debrief: AutomationDailyDebrief | null | undefined,
  latestReceipt: AlexandriaDebriefReceipt | null | undefined,
): AlexandriaDebriefReceipt | null {
  if (!debrief) return null;
  if (matchesDebriefReceipt(debrief, debrief.alexandria_receipt)) {
    return debrief.alexandria_receipt;
  }
  if (
    Array.isArray(debrief.unavailable_reasons) &&
    debrief.unavailable_reasons.some((reason) => SERVER_RECEIPT_FAIL_CLOSED_REASONS.has(reason))
  ) {
    return null;
  }
  return matchesDebriefReceipt(debrief, latestReceipt) ? latestReceipt : null;
}
