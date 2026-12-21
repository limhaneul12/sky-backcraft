//! Namespaced identities and canonical digests; never filesystem paths.

use super::LabError;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// Lowercase SHA-256, validated at every serialized input boundary.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
)]
#[serde(try_from = "String", into = "String")]
#[schemars(with = "String")]
pub struct ContentHash(String);

impl ContentHash {
    #[must_use]
    pub fn of_bytes(bytes: &[u8]) -> Self {
        Self(format!("{:x}", Sha256::digest(bytes)))
    }

    /// Hash deterministic Serde output without an intermediate JSON allocation.
    /// # Errors
    /// Returns a contract error if serialization fails.
    pub fn of_value(value: &impl Serialize) -> Result<Self, LabError> {
        let mut writer = Sha256::new();
        serde_json::to_writer(&mut writer, value)?;
        Ok(Self(format!("{:x}", writer.finalize())))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ContentHash {
    type Error = LabError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.len() == 64
            && value
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            Ok(Self(value))
        } else {
            Err(LabError::InvalidConfig("expected lowercase SHA-256".into()))
        }
    }
}
impl From<ContentHash> for String {
    fn from(value: ContentHash) -> Self {
        value.0
    }
}
impl fmt::Display for ContentHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What is wrong with an opaque identifier, naming the length or the first
/// offending character; `None` when it is acceptable.
fn identifier_violation(value: &str) -> Option<String> {
    if value.is_empty() {
        return Some("got an empty value".into());
    }
    if value.len() > 96 {
        return Some(format!("got {} bytes", value.len()));
    }
    value
        .char_indices()
        .find(|(_, c)| !(c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
        .map(|(at, c)| format!("found {c:?} at byte {at}"))
}

macro_rules! identifier {
    ($name:ident, $prefix:literal) => {
        #[derive(
            Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, JsonSchema,
        )]
        #[serde(try_from = "String", into = "String")]
        #[schemars(with = "String")]
        pub struct $name(String);
        impl $name {
            /// Validate an opaque identifier slice without allocating.
            /// # Errors
            /// Rejects empty, oversized or unsafe identifier characters.
            pub fn validate_str(value: &str) -> Result<(), LabError> {
                if let Some(found) = identifier_violation(value) {
                    return Err(LabError::InvalidConfig(format!(
                        "{} must contain 1..96 ASCII letters, digits, hyphens or underscores ({found}); e.g. review-20261221-01",
                        stringify!($name)
                    )));
                }
                Ok(())
            }
            /// Validate an opaque identifier (never a path or authorization token).
            /// # Errors
            /// Rejects empty, oversized or unsafe identifier characters.
            pub fn new(value: impl Into<String>) -> Result<Self, LabError> {
                let value = value.into();
                Self::validate_str(&value)?;
                Ok(Self(value))
            }
            #[must_use]
            pub fn from_seed(seed: &str) -> Self {
                Self(format!(
                    "{}-{}",
                    $prefix,
                    ContentHash::of_bytes(seed.as_bytes())
                ))
            }
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }
        impl TryFrom<String> for $name {
            type Error = LabError;
            fn try_from(value: String) -> Result<Self, Self::Error> {
                Self::new(value)
            }
        }
        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.0
            }
        }
        impl std::borrow::Borrow<str> for $name {
            fn borrow(&self) -> &str {
                &self.0
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }
    };
}

identifier!(RequestId, "request");
identifier!(DatasetId, "dataset");
identifier!(ObservationId, "obs");
identifier!(RawObjectId, "raw");
identifier!(RunId, "run");
identifier!(PlanId, "plan");
identifier!(ModelId, "model");
identifier!(JobId, "job");
identifier!(AttemptId, "attempt");
identifier!(SignalId, "signal");
identifier!(OrderId, "order");
identifier!(FillId, "fill");
identifier!(EpisodeId, "episode");
identifier!(EvidenceId, "evidence");
identifier!(EvidenceRevisionId, "revision");
identifier!(EvidenceSnapshotId, "evidence-snapshot");
identifier!(ArtifactId, "artifact");
identifier!(RuleSnapshotId, "rule");
identifier!(PolicyId, "policy");
identifier!(PolicyRevisionId, "policy-revision");
identifier!(SuiteId, "suite");
identifier!(SuiteCaseId, "suite-case");
identifier!(ScheduleId, "schedule");
identifier!(BackupId, "backup");
identifier!(PaperSessionId, "paper-session");

impl ArtifactId {
    /// Derive an immutable file identity within an explicit package/storage namespace.
    #[must_use]
    pub fn for_file(run_id: &RunId, relative_path: &str, sha256: &ContentHash) -> Self {
        Self::from_seed(&format!("{run_id}:{relative_path}:{sha256}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_identifier_message_names_the_character_length_and_an_example() {
        let colon = RequestId::new("review:1")
            .expect_err("colon is rejected")
            .to_string();
        assert!(colon.contains("RequestId must contain 1..96"), "{colon}");
        assert!(colon.contains("':' at byte 6"), "{colon}");
        assert!(colon.contains("e.g. review-20261221-01"), "{colon}");
        let long = RunId::new("a".repeat(97))
            .expect_err("too long")
            .to_string();
        assert!(long.contains("got 97 bytes"), "{long}");
        assert!(
            RunId::new("")
                .expect_err("empty")
                .to_string()
                .contains("empty")
        );
        assert!(RequestId::new("review-20261221-01").is_ok());
    }
}
