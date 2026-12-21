//! Tool envelope standard: the version a client checks, the default page size
//! and the one rule for paging inputs (`cursor` or its legacy name, never both).

use super::LabError;

/// Version of the tool envelope standard `lab_status` reports.
pub const TOOL_ENVELOPE_VERSION: &str = "1.0";

/// Page size of a list action whose request leaves `limit` out.
pub const DEFAULT_PAGE_LIMIT: u32 = 50;

/// Serde default for an omitted `limit`.
#[must_use]
pub const fn default_page_limit() -> u32 {
    DEFAULT_PAGE_LIMIT
}

const CURSOR_CONFLICT_PREFIX: &str = "paging input conflict: ";

/// The continuation a list request asked for: `cursor` (the previous answer's
/// `next_cursor`) or the legacy input `legacy_field` it replaces.
///
/// # Errors
/// Refuses a request that sends both.
pub fn page_cursor<T>(
    cursor: Option<T>,
    legacy: Option<T>,
    legacy_field: &str,
) -> Result<Option<T>, LabError> {
    match (cursor, legacy) {
        (Some(_), Some(_)) => Err(cursor_conflict(legacy_field)),
        (cursor, legacy) => Ok(cursor.or(legacy)),
    }
}

/// The refusal of a request that sends `cursor` together with `legacy_field`.
#[must_use]
pub fn cursor_conflict(legacy_field: &str) -> LabError {
    LabError::InvalidConfig(format!(
        "{CURSOR_CONFLICT_PREFIX}send cursor or {legacy_field}, not both"
    ))
}

/// Every legacy paging input a list request may carry instead of `cursor`.
const LEGACY_PAGE_INPUTS: [&str; 5] = [
    "offset",
    "after_sequence",
    "after_session_id",
    "after_policy_id",
    "before_revision_number",
];

/// The legacy paging input a raw request sends together with a `cursor`, so the
/// boundary can refuse it before any handler or database call.
#[must_use]
pub fn conflicting_legacy_input(
    arguments: &serde_json::Map<String, serde_json::Value>,
) -> Option<&'static str> {
    let sent = |key: &str| arguments.get(key).is_some_and(|value| !value.is_null());
    if !sent("cursor") {
        return None;
    }
    LEGACY_PAGE_INPUTS.into_iter().find(|key| sent(key))
}

/// The legacy field named by a [`page_cursor`] refusal.
pub(crate) fn cursor_conflict_field(message: &str) -> Option<&str> {
    message
        .strip_prefix(CURSOR_CONFLICT_PREFIX)?
        .strip_prefix("send cursor or ")?
        .strip_suffix(", not both")
}

const PAGE_LIMIT_PREFIX: &str = "page limit out of range: ";

/// A `limit` outside `1..=max`.
///
/// # Errors
/// Refuses the limit with its value and the allowed range.
pub fn validate_page_limit(limit: u32, max: u32) -> Result<(), LabError> {
    if (1..=max).contains(&limit) {
        Ok(())
    } else {
        Err(LabError::InvalidConfig(format!(
            "{PAGE_LIMIT_PREFIX}limit is {limit}, allowed 1..={max}"
        )))
    }
}

/// The requested value and allowed range of a [`validate_page_limit`] refusal.
pub(crate) fn page_limit_parts(message: &str) -> Option<(&str, &str)> {
    message
        .strip_prefix(PAGE_LIMIT_PREFIX)?
        .strip_prefix("limit is ")?
        .split_once(", allowed ")
}
