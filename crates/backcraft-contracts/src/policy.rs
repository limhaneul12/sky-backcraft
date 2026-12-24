//! Immutable policy definitions, revisions and deterministic evaluation traces.

mod ast;
#[cfg(test)]
mod tests;
mod trace;
mod validation;

pub use ast::*;
pub use trace::*;

use super::{ContentHash, PolicyId, PolicyRevisionId, RequestId, StrategyKind, UtcTimestamp};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const POLICY_SCHEMA_VERSION: &str = "1.0";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum PolicyOrigin {
    User,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyRevisionRef {
    pub policy_id: PolicyId,
    pub revision_id: PolicyRevisionId,
    pub definition_digest: ContentHash,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FrozenPolicyRevision {
    pub reference: PolicyRevisionRef,
    pub revision_number: u32,
    pub parent_revision_id: Option<PolicyRevisionId>,
    pub family: StrategyKind,
    pub origin: PolicyOrigin,
    pub definition: PolicyDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyRevision {
    pub snapshot: FrozenPolicyRevision,
    pub request_id: RequestId,
    pub created_at: UtcTimestamp,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PolicyDefinition {
    pub schema_version: String,
    pub name: String,
    pub description: String,
    pub program: PolicyProgram,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "SCREAMING_SNAKE_CASE", deny_unknown_fields)]
pub enum PolicyProgram {
    Rules { program: RulesProgram },
}
