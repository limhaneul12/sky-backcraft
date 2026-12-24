//! Tool envelope standard: the version a client checks, the default page size,
//! and bounded page-limit validation.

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
