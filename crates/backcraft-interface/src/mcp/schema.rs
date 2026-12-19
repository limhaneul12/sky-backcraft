//! MCP input-schema projections: host-extensible tagged unions and the
//! schema-only inputs of the paper review and saved decision analysis tools.

use crate::contracts::DecisionAnalysisQuery;
use rmcp::model::JsonObject;
use schemars::JsonSchema;
use serde::Deserialize;

pub(super) fn tagged_schema<T: JsonSchema + 'static>() -> std::sync::Arc<JsonObject> {
    let mut schema = rmcp::handler::server::common::schema_for_type::<T>()
        .as_ref()
        .clone();
    let root_keys_supported = schema.keys().all(|key| {
        matches!(
            key.as_str(),
            "$defs" | "definitions" | "title" | "description" | "type" | "oneOf" | "$schema"
        )
    });
    let root_type_supported = schema
        .get("type")
        .is_none_or(|value| value.as_str() == Some("object"));
    let host_extensible_union = if !root_keys_supported || !root_type_supported {
        None
    } else {
        schema
            .get("oneOf")
            .and_then(serde_json::Value::as_array)
            .and_then(|branches| host_extensible_branches(branches))
    };
    // Internally tagged enums are object-shaped at the wire even though Schemars
    // expresses their alternatives with oneOf and omits the common root type.
    schema.insert("type".into(), serde_json::Value::String("object".into()));
    if let Some((union_fields, branches)) = host_extensible_union {
        // Root closure allows host-added properties; absent-field guards keep
        // fields exclusive to another action invalid within each oneOf branch.
        let properties = union_fields
            .into_iter()
            .map(|(name, mut variants)| {
                let field_schema = if variants.len() == 1 {
                    variants.remove(0)
                } else {
                    serde_json::json!({"anyOf": variants})
                };
                (name, field_schema)
            })
            .collect();
        schema.insert("properties".into(), serde_json::Value::Object(properties));
        schema.insert(
            "additionalProperties".into(),
            serde_json::Value::Bool(false),
        );
        schema.insert("oneOf".into(), serde_json::Value::Array(branches));
    }
    std::sync::Arc::new(schema)
}

/// The distinct schemas the branches of a `oneOf` give each of their fields.
type FieldVariants = std::collections::BTreeMap<String, Vec<serde_json::Value>>;

/// Closes every branch of a `oneOf` over its own fields and gathers, per field, the distinct
/// schemas the branches give it. `None` when a branch is not a closed plain object.
fn host_extensible_branches(
    branches: &[serde_json::Value],
) -> Option<(FieldVariants, Vec<serde_json::Value>)> {
    if branches.is_empty() {
        return None;
    }
    // Root property schemas are the distinct branch schemas of each field, so a host that
    // drops `oneOf` still sees types.
    let mut union_fields = FieldVariants::new();
    let mut branch_fields = Vec::with_capacity(branches.len());
    for branch in branches {
        let branch_object = branch.as_object()?;
        if branch_object.keys().any(|key| {
            !matches!(
                key.as_str(),
                "type"
                    | "properties"
                    | "required"
                    | "additionalProperties"
                    | "title"
                    | "description"
                    | "$schema"
            )
        }) {
            return None;
        }
        if !matches!(
            branch_object.get("type"),
            Some(serde_json::Value::String(kind)) if kind == "object"
        ) || !matches!(
            branch_object.get("additionalProperties"),
            Some(serde_json::Value::Bool(false))
        ) {
            return None;
        }
        let properties = branch_object.get("properties")?.as_object()?;
        for (name, field_schema) in properties {
            let variants = union_fields.entry(name.clone()).or_default();
            if !variants.contains(field_schema) {
                variants.push(field_schema.clone());
            }
        }
        branch_fields.push(
            properties
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
        );
    }
    let transformed_branches = branches
        .iter()
        .cloned()
        .zip(branch_fields)
        .map(|(mut branch, fields)| {
            let branch_object = branch.as_object_mut()?;
            branch_object.remove("additionalProperties");
            let absent_fields = union_fields
                .keys()
                .filter(|name| !fields.contains(*name))
                .map(|name| serde_json::json!({"required": [name]}))
                .collect::<Vec<_>>();
            if !absent_fields.is_empty() {
                branch_object.insert(
                    "not".to_owned(),
                    serde_json::json!({"anyOf": absent_fields}),
                );
            }
            Some(branch)
        })
        .collect::<Option<Vec<_>>>()?;
    Some((union_fields, transformed_branches))
}

#[expect(
    dead_code,
    reason = "schema-only MCP input projection; runtime validation stays on PaperReviewQuery"
)]
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum PaperReviewToolInput {
    Decision {
        selection: crate::contracts::PaperReviewSelection,
    },
    AuditRules {
        selection: crate::contracts::PaperReviewSelection,
    },
    AuditIndicators {
        selection: crate::contracts::PaperReviewSelection,
        max_source_bars: u32,
    },
    CompareContract {
        selection: crate::contracts::PaperReviewSelection,
        contract: crate::contracts::MachineContractComparisonInput,
    },
    Counterfactual {
        request: PaperReviewCounterfactualInput,
    },
    Shadow {
        request: crate::contracts::PaperShadowRequest,
    },
}

#[expect(
    dead_code,
    reason = "opaque counterfactual request objects exist here only to generate the MCP schema"
)]
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct PaperReviewCounterfactualInput {
    #[schemars(length(
        min = 1,
        max = crate::contracts::MAX_COUNTERFACTUAL_CANDIDATES
    ))]
    candidates: Vec<std::collections::BTreeMap<String, serde_json::Value>>,
    #[schemars(length(
        min = 1,
        max = crate::contracts::MAX_COUNTERFACTUAL_VARIANTS
    ))]
    variants: Vec<std::collections::BTreeMap<String, serde_json::Value>>,
}

/// MCP-only schema projection. Runtime validation continues to use `PaperReviewQuery`.
#[must_use]
pub fn paper_review_tool_input_schema() -> std::sync::Arc<JsonObject> {
    tagged_schema::<PaperReviewToolInput>()
}

/// Host-extensible schema over the same typed contract used by saved-fact analysis.
#[must_use]
pub fn decision_analysis_tool_input_schema() -> std::sync::Arc<JsonObject> {
    tagged_schema::<DecisionAnalysisToolInput>()
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum DecisionAnalysisToolInput {
    Overview {
        population: crate::contracts::DecisionAnalysisPopulation,
    },
    Decisions {
        selection: crate::contracts::DecisionAnalysisSelection,
        #[serde(default)]
        page: crate::contracts::DecisionAnalysisPageRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filter: Option<crate::contracts::DecisionAnalysisDecisionFilter>,
    },
    Decision {
        selection: crate::contracts::DecisionAnalysisSelection,
        decision_id: crate::contracts::DecisionAnalysisDecisionId,
        #[serde(default)]
        detail: DecisionAnalysisDetailFormat,
    },
    Compare {
        selection: crate::contracts::DecisionAnalysisSelection,
        decision_id: crate::contracts::DecisionAnalysisDecisionId,
        against: crate::contracts::DecisionAnalysisComparisonTarget,
    },
}

#[derive(Debug, Default, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum DecisionAnalysisDetailFormat {
    Summary,
    #[default]
    Trace,
}

impl DecisionAnalysisToolInput {
    pub(super) fn into_query(self) -> (DecisionAnalysisQuery, DecisionAnalysisDetailFormat) {
        match self {
            Self::Overview { population } => (
                DecisionAnalysisQuery::Overview { population },
                DecisionAnalysisDetailFormat::Trace,
            ),
            Self::Decisions {
                selection,
                page,
                filter,
            } => (
                DecisionAnalysisQuery::Decisions {
                    selection,
                    page,
                    filter,
                },
                DecisionAnalysisDetailFormat::Trace,
            ),
            Self::Decision {
                selection,
                decision_id,
                detail,
            } => (
                DecisionAnalysisQuery::Decision {
                    selection,
                    decision_id,
                },
                detail,
            ),
            Self::Compare {
                selection,
                decision_id,
                against,
            } => (
                DecisionAnalysisQuery::Compare {
                    selection,
                    decision_id,
                    against,
                },
                DecisionAnalysisDetailFormat::Trace,
            ),
        }
    }
}

#[cfg(test)]
mod tests;
