//! A page size the schema accepts never produces a response over the
//! transport cap: the page is cut at a record boundary and says so.

use super::*;

mod transport;

fn model() -> ModelId {
    ModelId::new("model-budget").expect("model id")
}

/// A signals page shaped like `result_page_value` output, with `count`
/// records of about `record_bytes` each, starting at `start` of `total`.
fn page(count: u64, record_bytes: usize, start: u64, total: u64) -> serde_json::Value {
    let records = (0..count)
        .map(|index| {
            serde_json::json!({
                "context": {"model_id": "model-budget", "event_seq": start + index},
                "policy_trace": "x".repeat(record_bytes),
            })
        })
        .collect::<Vec<_>>();
    let next = start + count;
    serde_json::json!({
        "section": "signals",
        "page": {
            "records": records,
            "returned_count": count,
            "total_count": total,
            "next_cursor": (next < total)
                .then(|| serde_json::json!({"model_id": "model-budget", "offset": next})),
            "truncated_reason": (next < total).then_some("LIMIT"),
        }
    })
}

fn encoded_len(result: &CallToolResult) -> usize {
    serde_json::to_vec(result).expect("encode result").len()
}

fn returned_page(result: &CallToolResult) -> serde_json::Value {
    let text = result.content[0]
        .as_text()
        .expect("text content")
        .text
        .clone();
    serde_json::from_str::<serde_json::Value>(&text).expect("page json")["page"].clone()
}

#[test]
fn hundred_large_signals_are_cut_to_the_byte_budget_with_a_resumable_cursor() {
    let budget = crate::transport::MAX_RESPONSE_BYTES;
    let full = page(100, 8_000, 200, 1_000);
    let result = ledger_page_result(&full, 200, &model(), budget).expect("page result");
    assert_ne!(result.is_error, Some(true));
    assert!(encoded_len(&result) <= budget, "{}", encoded_len(&result));

    let page = returned_page(&result);
    let kept = page["records"].as_array().expect("records").len();
    assert!((1..100).contains(&kept), "{kept}");
    assert_eq!(page["returned_count"], kept);
    assert_eq!(page["total_count"], 1_000);
    assert_eq!(page["truncated_reason"], "BYTE_BUDGET");
    assert_eq!(page["next_cursor"]["model_id"], "model-budget");
    assert_eq!(page["next_cursor"]["offset"], 200 + kept);
    assert_eq!(
        page["records"][kept - 1]["context"]["event_seq"],
        200 + kept - 1
    );
}

#[test]
fn a_cut_last_page_still_gets_a_cursor_for_the_rest() {
    let budget = crate::transport::MAX_RESPONSE_BYTES;
    let last = page(100, 8_000, 900, 1_000);
    let result = ledger_page_result(&last, 900, &model(), budget).expect("page result");
    let page = returned_page(&result);
    let kept = page["records"].as_array().expect("records").len();
    assert!(kept < 100);
    assert_eq!(page["truncated_reason"], "BYTE_BUDGET");
    assert_eq!(page["next_cursor"]["offset"], 900 + kept);
}

#[test]
fn a_page_within_the_budget_is_returned_unchanged() {
    let small = page(100, 100, 0, 150);
    let result = ledger_page_result(&small, 0, &model(), crate::transport::MAX_RESPONSE_BYTES)
        .expect("page result");
    assert_eq!(returned_page(&result), small["page"]);
}

#[test]
fn a_single_record_over_the_budget_is_refused_without_a_partial_page() {
    let huge = page(1, 4_096, 7, 9);
    let result = ledger_page_result(&huge, 7, &model(), 2_048).expect("tool result");
    assert_eq!(result.is_error, Some(true));
    let text = result.content[0].as_text().expect("text").text.clone();
    assert!(text.starts_with("RESOURCE_LIMIT: "), "{text}");
    assert!(text.contains("signals record at offset 7"), "{text}");

    // The refusal names the record and gives the cursor past it.
    let hint = result.structured_content.expect("structured hint");
    assert_eq!(hint["error_code"], "RESOURCE_LIMIT");
    assert_eq!(hint["offending_field"], "signals[7]");
    assert_eq!(hint["allowed"], "2048 bytes");
    assert_eq!(
        hint["skip_cursor"],
        serde_json::json!({"model_id": "model-budget", "offset": 8})
    );
    assert_eq!(hint["record"]["offset"], 7);
    assert_eq!(hint["record"]["context"]["event_seq"], 7);
    let record_bytes = serde_json::to_vec(&huge["page"]["records"][0])
        .expect("encode record")
        .len();
    assert_eq!(hint["record"]["encoded_bytes"], record_bytes);
    assert_eq!(hint["requested"], format!("{record_bytes} bytes"));
}
