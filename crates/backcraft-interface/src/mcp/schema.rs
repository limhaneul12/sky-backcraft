//! MCP input-schema projection: host-extensible tagged unions.

use rmcp::model::JsonObject;
use schemars::JsonSchema;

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
        // Root closure allows host-added properties. A field of another action
        // passes the schema; serde rejects it when the call is parsed.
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

/// Hands every branch of a `oneOf` to the root closure and gathers, per field, the distinct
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
    }
    let transformed_branches = branches
        .iter()
        .cloned()
        .map(|mut branch| {
            branch.as_object_mut()?.remove("additionalProperties");
            Some(branch)
        })
        .collect::<Option<Vec<_>>>()?;
    Some((union_fields, transformed_branches))
}

#[cfg(test)]
mod tests;
