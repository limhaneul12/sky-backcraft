use super::*;
use crate::contracts::{DecisionAnalysisQuery, PaperReviewQuery};
use crate::mcp::{LabMcpService, tool_minimal_invocation_example};

#[test]
fn decision_detail_selector_is_optional_and_limited_to_decision_action() {
    let schema = tagged_schema::<DecisionAnalysisQuery>();
    let branches = schema["oneOf"]
        .as_array()
        .expect("decision analysis schema is a tagged union");
    let decision = branches
        .iter()
        .find(|branch| branch["properties"]["action"]["const"] == "decision")
        .expect("decision action is present");
    assert!(decision["properties"].get("detail").is_some());
    assert!(
        !decision["required"]
            .as_array()
            .is_some_and(|required| required.iter().any(|field| field == "detail"))
    );
    // The schema no longer guards a field of another action; the call-time parse refuses it.
    assert!(schema.get("not").is_none() && decision.get("not").is_none());
    let overview = tool_minimal_invocation_example("decision_analysis_query")
        .expect("decision example is available");
    let mut invalid_overview = overview;
    invalid_overview["detail"] = serde_json::json!("summary");
    let arguments = invalid_overview
        .as_object()
        .cloned()
        .expect("decision example is an object");
    let refused = crate::mcp::tool_result::parse_arguments::<DecisionAnalysisQuery>(
        "decision_analysis_query",
        arguments,
    )
    .expect_err("a decision-only field on overview is refused at call time");
    assert_eq!(refused.code, rmcp::model::ErrorCode::INVALID_PARAMS);
}

/// Each action field typed as the union of the distinct schemas its branches give it.
fn expected_root_properties(
    branches: &[serde_json::Value],
) -> serde_json::Map<String, serde_json::Value> {
    let mut variants = std::collections::BTreeMap::<String, Vec<serde_json::Value>>::new();
    for branch in branches {
        for (name, schema) in branch["properties"]
            .as_object()
            .expect("supported action branches declare object properties")
        {
            let known = variants.entry(name.clone()).or_default();
            if !known.contains(schema) {
                known.push(schema.clone());
            }
        }
    }
    variants
        .into_iter()
        .map(|(name, mut known)| {
            let schema = if known.len() == 1 {
                known.remove(0)
            } else {
                serde_json::json!({"anyOf": known})
            };
            (name, schema)
        })
        .collect()
}

#[test]
fn tagged_schema_preserves_action_constraints_and_serde_closure()
-> Result<(), Box<dyn std::error::Error>> {
    let original = serde_json::to_value(
        rmcp::handler::server::common::schema_for_type::<PaperReviewQuery>().as_ref(),
    )?;
    let projected = serde_json::to_value(tagged_schema::<PaperReviewQuery>().as_ref())?;
    let original_branches = original["oneOf"]
        .as_array()
        .expect("paper review input is an internally tagged enum");
    let projected_branches = projected["oneOf"]
        .as_array()
        .expect("projected paper review input remains a tagged union");
    assert_eq!(projected_branches.len(), original_branches.len());

    let root_properties = expected_root_properties(original_branches);
    assert_eq!(
        projected["properties"],
        serde_json::Value::Object(root_properties),
        "the root types every action field as the union of its branch schemas"
    );
    assert_eq!(projected["additionalProperties"], false);
    assert!(projected["properties"].get("link_id").is_none());

    for (original_branch, projected_branch) in original_branches.iter().zip(projected_branches) {
        // Only the branch closure moves to the root; no absent-field guard is added.
        let mut expected_branch = original_branch.clone();
        assert_eq!(
            expected_branch
                .as_object_mut()
                .expect("action branch is an object schema")
                .remove("additionalProperties"),
            Some(serde_json::Value::Bool(false))
        );
        assert!(projected_branch.get("not").is_none());
        if let Some(selection) = original_branch["properties"].get("selection") {
            assert_eq!(selection["additionalProperties"], false);
        }
        assert_eq!(
            projected_branch, &expected_branch,
            "original properties, required fields, and nested schemas remain intact"
        );
    }
    assert_eq!(projected["$defs"], original["$defs"]);

    let original_struct = serde_json::to_value(
        rmcp::handler::server::common::schema_for_type::<crate::contracts::PaperReviewSelection>()
            .as_ref(),
    )?;
    let projected_struct =
        serde_json::to_value(tagged_schema::<crate::contracts::PaperReviewSelection>().as_ref())?;
    let mut expected_struct = original_struct;
    expected_struct["type"] = serde_json::json!("object");
    assert_eq!(
        projected_struct, expected_struct,
        "struct schemas stay unchanged"
    );

    let valid = serde_json::json!({
        "action": "decision",
        "selection": {
            "session_id": "6c9b0244-359d-4d2f-96d0-bb3ce810e2e4",
            "event_sequence": 1,
            "as_of_sequence": 1
        }
    });
    assert!(serde_json::from_value::<PaperReviewQuery>(valid.clone()).is_ok());

    let mut cross_action_field = valid.clone();
    cross_action_field["max_source_bars"] = serde_json::json!(32);
    assert!(serde_json::from_value::<PaperReviewQuery>(cross_action_field).is_err());

    let mut host_only_field = valid.clone();
    host_only_field["link_id"] = serde_json::json!("host-routing-id");
    assert!(serde_json::from_value::<PaperReviewQuery>(host_only_field).is_err());

    let mut missing_required = valid;
    missing_required
        .as_object_mut()
        .unwrap()
        .remove("selection");
    assert!(serde_json::from_value::<PaperReviewQuery>(missing_required).is_err());
    Ok(())
}

#[test]
fn tagged_schema_static_tool_catalog_keeps_root_compositions_host_extensible()
-> Result<(), Box<dyn std::error::Error>> {
    let tools = LabMcpService::tool_catalog();
    // Every lane serves the catalog's input schema unchanged: one schema per tool.
    for (exposure, trading_enabled) in [
        (crate::mcp::McpExposure::Desktop, false),
        (crate::mcp::McpExposure::Cli, false),
        (crate::mcp::McpExposure::Local, false),
        (crate::mcp::McpExposure::Trading, false),
        (crate::mcp::McpExposure::Trading, true),
    ] {
        for served in LabMcpService::exposed_tool_router(exposure, trading_enabled).list_all() {
            let catalog = tools
                .iter()
                .find(|tool| tool.name == served.name)
                .expect("every served tool is in the catalog");
            assert_eq!(served.input_schema, catalog.input_schema, "{}", served.name);
        }
    }
    let mut composed_tools = 0;
    for tool in tools {
        let schema = serde_json::to_value(&tool.input_schema)?;
        let composition_names = ["oneOf", "anyOf", "allOf"]
            .into_iter()
            .filter(|name| schema.get(*name).is_some())
            .collect::<Vec<_>>();
        if composition_names.is_empty() {
            continue;
        }
        composed_tools += 1;

        assert_eq!(schema["type"], "object", "{} input schema", tool.name);
        assert_eq!(
            schema["additionalProperties"], false,
            "{} input root must close unknown fields",
            tool.name
        );
        let root_properties = schema["properties"]
            .as_object()
            .expect("composed MCP input schema declares root properties");
        let mut union_fields = std::collections::BTreeSet::new();
        for composition in &composition_names {
            let branches = schema[*composition]
                .as_array()
                .expect("root JSON Schema composition is an array");
            for branch in branches {
                assert_ne!(
                    branch.get("additionalProperties"),
                    Some(&serde_json::Value::Bool(false)),
                    "{} {composition} branch cannot close host-added root properties",
                    tool.name
                );
                assert!(
                    branch.get("not").is_none(),
                    "{} {composition} branch carries no absent-field guard; serde refuses other actions' fields",
                    tool.name
                );
                if let Some(properties) =
                    branch.get("properties").and_then(|value| value.as_object())
                {
                    union_fields.extend(properties.keys().cloned());
                }
            }
        }
        assert_eq!(
            root_properties
                .keys()
                .cloned()
                .collect::<std::collections::BTreeSet<_>>(),
            union_fields,
            "{} root properties declare exactly the composed action fields",
            tool.name
        );
        assert!(
            root_properties
                .values()
                .all(|value| value != &serde_json::json!({})),
            "{} root properties carry the branch types for hosts that drop oneOf",
            tool.name
        );
    }
    assert!(
        composed_tools > 0,
        "the tool catalog contains composed schemas"
    );
    Ok(())
}
