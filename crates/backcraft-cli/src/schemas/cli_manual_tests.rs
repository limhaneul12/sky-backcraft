//! The CLI skill guide (`skill_backcraft/cli_skill_guide/`: the `CLI.md` index and
//! one `<tool>.md` per tool beside it) against the tools
//! the CLI lane actually serves: the same file set, an index link to every file,
//! and request examples whose top-level keys and action tag the served input
//! schema accepts.

use backcraft_cli::contracts::LabError;
use backcraft_interface::mcp::{LabMcpService, McpExposure};
use rmcp::ServiceExt as _;
use rmcp::model::{JsonObject, Tool};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn guide_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../skill_backcraft/cli_skill_guide")
}

/// `tools/list` of an in-process server under the CLI exposure, as `backcraft tools` sees it.
fn served_cli_tools() -> Result<BTreeMap<String, Tool>, Box<dyn std::error::Error>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let root = crate::test_support::TempRoot::new("cli-manual")?;
    let tools = crate::runtime()?.block_on(async {
        let owner = backcraft_storage::storage::owner::DatabaseOwner::open(root.0.clone())?;
        let upbit =
            backcraft_market::market_data::UpbitClient::synthetic_local("http://127.0.0.1:9")?;
        let jobs = backcraft_runtime::jobs::JobRuntime::start(
            owner.handle(),
            upbit.clone(),
            root.0.clone(),
            None,
        )
        .await?;
        let (exchange, controllers) =
            backcraft_upbit::upbit::UpbitExchangeService::credential_free_mock();
        let controls = backcraft_runtime::control_services::ExchangeControlServices::new(
            owner.handle().with_priority_default(),
            &exchange,
            &controllers,
        );
        let service = LabMcpService::new_with_exchange(
            owner.handle(),
            upbit,
            jobs.service(),
            McpExposure::Cli,
            exchange,
            controls,
        );
        let (server_io, client_io) = tokio::io::duplex(1 << 20);
        let server = tokio::spawn(async move {
            let running = service.serve(server_io).await.map_err(|e| e.to_string())?;
            running.waiting().await.map_err(|e| e.to_string())?;
            Ok::<(), String>(())
        });
        let client = ().serve(client_io).await.map_err(|e| LabError::Internal(e.to_string()))?;
        let listed = client
            .list_all_tools()
            .await
            .map_err(|e| LabError::Internal(e.to_string()));
        client
            .cancel()
            .await
            .map_err(|e| LabError::Internal(e.to_string()))?;
        let _ = server.await;
        jobs.shutdown().await?;
        owner.shutdown()?;
        listed
    })?;
    Ok(tools
        .into_iter()
        .map(|tool| (tool.name.to_string(), tool))
        .collect())
}

/// String values a schema node admits: `const`, `enum`, and through `$ref`,
/// `oneOf` and `anyOf`.
fn admitted_values(node: &Value, definitions: Option<&Value>, values: &mut BTreeSet<String>) {
    if let Some(name) = node
        .get("$ref")
        .and_then(Value::as_str)
        .and_then(|reference| reference.strip_prefix("#/$defs/"))
        && let Some(definition) = definitions.and_then(|definitions| definitions.get(name))
    {
        admitted_values(definition, definitions, values);
    }
    if let Some(value) = node.get("const").and_then(Value::as_str) {
        values.insert(value.to_owned());
    }
    for key in ["enum", "oneOf", "anyOf"] {
        for item in node
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            match item.as_str() {
                Some(value) => {
                    values.insert(value.to_owned());
                }
                None => admitted_values(item, definitions, values),
            }
        }
    }
}

/// The string a tagged-union variant fixes `property` to (`const`, or a one-value `enum`).
fn fixed<'a>(variant: &'a Value, property: &str) -> Option<&'a str> {
    let tag = variant.get("properties")?.get(property)?;
    tag.get("const").and_then(Value::as_str).or_else(|| {
        match tag.get("enum")?.as_array()?.as_slice() {
            [only] => only.as_str(),
            _ => None,
        }
    })
}

/// The tag property every `oneOf`/`anyOf` variant fixes to one string (`action`
/// preferred) with the values it takes, or the root `action` property's values.
fn tag_values(schema: &JsonObject) -> Option<(String, BTreeSet<String>)> {
    let variants = ["oneOf", "anyOf"]
        .into_iter()
        .find_map(|union| schema.get(union)?.as_array())
        .map_or(&[][..], Vec::as_slice);
    let first = variants
        .first()
        .and_then(|first| first.get("properties")?.as_object());
    let candidates = first
        .into_iter()
        .flat_map(|properties| properties.keys())
        .filter(|property| {
            variants
                .iter()
                .all(|variant| fixed(variant, property).is_some())
        })
        .collect::<Vec<_>>();
    let tag = match candidates.as_slice() {
        [only] => Some((*only).clone()),
        several => several
            .iter()
            .find(|p| p.as_str() == "action")
            .map(|p| (*p).clone()),
    };
    if let Some(tag) = tag {
        let values = variants
            .iter()
            .filter_map(|variant| fixed(variant, &tag).map(ToOwned::to_owned))
            .collect();
        return Some((tag, values));
    }
    let action = schema.get("properties")?.get("action")?;
    let mut values = BTreeSet::new();
    admitted_values(action, schema.get("$defs"), &mut values);
    Some(("action".to_owned(), values))
}

/// Every fenced `json` code block of a Markdown document.
fn json_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current: Option<String> = None;
    for line in text.lines() {
        match (&mut current, line.trim_start()) {
            (None, "```json") => current = Some(String::new()),
            (Some(block), fence) if fence.starts_with("```") => {
                blocks.push(std::mem::take(block));
                current = None;
            }
            (Some(block), _) => {
                block.push_str(line);
                block.push('\n');
            }
            (None, _) => {}
        }
    }
    blocks
}

/// Findings of one request example against its tool's served input schema.
fn example_findings(tool: &str, schema: &JsonObject, block: &str) -> Vec<String> {
    let request = match serde_json::from_str::<Value>(block) {
        Ok(Value::Object(request)) => request,
        Ok(_) => return vec![format!("{tool}: a ```json example is not a JSON object")],
        Err(error) => return vec![format!("{tool}: a ```json example does not parse: {error}")],
    };
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .map(|properties| properties.keys().collect::<BTreeSet<_>>())
        .unwrap_or_default();
    let mut findings = request
        .keys()
        .filter(|key| !properties.contains(key))
        .map(|key| format!("{tool}: example field {key} is not in the served input schema"))
        .collect::<Vec<_>>();
    if let Some((tag, values)) = tag_values(schema) {
        match request.get(&tag).and_then(Value::as_str) {
            Some(value) if values.contains(value) => {}
            Some(value) => findings.push(format!(
                "{tool}: example {tag} {value} is not one of {values:?}"
            )),
            None if schema.contains_key("oneOf") || schema.contains_key("anyOf") => {
                findings.push(format!("{tool}: example has no {tag}"));
            }
            None => {}
        }
    }
    findings
}

#[test]
fn cli_manual_has_one_checked_file_per_served_cli_tool() -> TestResult {
    let tools = served_cli_tools()?;
    assert!(!tools.is_empty(), "the CLI lane serves tools");
    let served = tools.keys().cloned().collect::<BTreeSet<_>>();
    let root = guide_root();

    let mut files = BTreeSet::new();
    for entry in std::fs::read_dir(&root)? {
        let path = entry?.path();
        if path.extension().is_some_and(|extension| extension == "md")
            && path.file_name().is_some_and(|name| name != "CLI.md")
        {
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            files.insert(stem.into_owned());
        }
    }
    assert_eq!(
        files, served,
        "<tool>.md pages beside CLI.md are exactly the CLI-lane tools"
    );

    let index = std::fs::read_to_string(root.join("CLI.md"))?;
    let linked = index
        .split("](")
        .skip(1)
        .filter_map(|rest| rest.split_once(')')?.0.strip_suffix(".md"))
        .filter(|name| !name.contains('/'))
        .map(ToOwned::to_owned)
        .collect::<BTreeSet<_>>();
    assert_eq!(
        linked, served,
        "CLI.md links every CLI tool's file and nothing else"
    );

    let mut findings = Vec::new();
    for (name, tool) in &tools {
        let text = std::fs::read_to_string(root.join(format!("{name}.md")))?;
        if !text.starts_with(&format!("# {name}\n")) {
            findings.push(format!("{name}: the file must start with `# {name}`"));
        }
        let blocks = json_blocks(&text);
        if blocks.is_empty() {
            findings.push(format!("{name}: no ```json request example"));
        }
        for block in &blocks {
            findings.extend(example_findings(name, &tool.input_schema, block));
        }
    }
    assert!(findings.is_empty(), "{}", findings.join("\n"));
    Ok(())
}

#[test]
fn example_check_refuses_unknown_fields_and_actions() {
    let schema: JsonObject = serde_json::from_value(serde_json::json!({
        "oneOf": [
            {"properties": {"action": {"const": "get"}, "id": {"type": "string"}}},
            {"properties": {"action": {"const": "list"}}}
        ],
        "properties": {"action": {"type": "string"}, "id": {"type": "string"}}
    }))
    .expect("object literal");
    assert!(example_findings("t", &schema, r#"{"action":"get","id":"x"}"#).is_empty());
    assert_eq!(
        example_findings("t", &schema, r#"{"action":"nope"}"#).len(),
        1
    );
    assert_eq!(
        example_findings("t", &schema, r#"{"action":"get","idd":"x"}"#).len(),
        1
    );
    assert_eq!(example_findings("t", &schema, r#"{"id":"x"}"#).len(), 1);
    assert_eq!(example_findings("t", &schema, "{\"action\": …}").len(), 1);
}
