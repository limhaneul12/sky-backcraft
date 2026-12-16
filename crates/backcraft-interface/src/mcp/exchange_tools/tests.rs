use super::*;

#[test]
fn closed_order_page_is_stable_and_reports_the_provider_cap()
-> Result<(), Box<dyn std::error::Error>> {
    let order = |uuid: &str, created_at: &str| -> Result<UpbitOrderDetail, serde_json::Error> {
        serde_json::from_value(serde_json::json!({
            "uuid": uuid,
            "side": "bid",
            "ord_type": "limit",
            "state": "done",
            "market": "KRW-BTC",
            "created_at": created_at
        }))
    };
    let same_time = "2026-11-11T00:00:00+00:00";
    let records = vec![
        order("order-b", same_time)?,
        order("order-c", "2026-11-10T23:59:00+00:00")?,
        order("order-a", same_time)?,
    ];
    let first = closed_orders_page(records.clone(), 1, 2, false, true)?;
    assert_eq!(
        first
            .records
            .iter()
            .map(|record| record.uuid.as_str())
            .collect::<Vec<_>>(),
        ["order-a", "order-b"]
    );
    assert_eq!(first.next_page, Some(2));
    assert_eq!(first.truncated_reason, Some("PAGE_LIMIT_REACHED"));

    let second = closed_orders_page(records.clone(), 2, 2, false, true)?;
    assert_eq!(first.snapshot_digest, second.snapshot_digest);
    assert_eq!(
        second
            .records
            .iter()
            .map(|record| record.uuid.as_str())
            .collect::<Vec<_>>(),
        ["order-c"]
    );
    assert_eq!(second.next_page, None);
    assert_eq!(second.truncated_reason, None);

    let legacy = closed_orders_page(records.clone(), 1, 2, false, false)?;
    assert_eq!(
        legacy
            .records
            .iter()
            .map(|record| record.uuid.as_str())
            .collect::<Vec<_>>(),
        ["order-b", "order-c"]
    );
    assert_eq!(legacy.next_page, None);
    assert_eq!(legacy.truncated_reason, Some("TIME_RANGE_OR_LIMIT_REACHED"));
    assert_eq!(legacy.snapshot_digest, first.snapshot_digest);

    let capped = closed_orders_page(records, 1, 2, true, true)?;
    assert_eq!(
        capped.truncated_reason,
        Some("POSSIBLY_TRUNCATED_AT_UPBIT_LIMIT_NARROW_TIME_RANGE")
    );
    Ok(())
}
