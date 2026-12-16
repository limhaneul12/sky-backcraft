use super::*;
use crate::mcp::result_text;

/// Storage bounds the chart by its compact JSON (352 KiB in `equity_chart.rs`).
/// The tool result built from a chart at that bound must still fit the
/// transport cap once encoded, and a chart past the cap is a tool error.
#[test]
fn saturated_equity_chart_fits_the_transport_cap() -> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{
        AccountMark, AccountState, AssetQuantity, EventContext, MarkKind, MarketId, ModelId,
        ObservationId, PriceKrw, QuoteAmount, RunId, SignedAmount, UtcTimestamp, Weight,
    };
    use rust_decimal::Decimal;
    const STORAGE_PROJECTION_BYTES: usize = 352 * 1024;

    let run_id = RunId::new("run-saturated-chart")?;
    let model_id = ModelId::new("model-saturated-chart")?;
    let at = UtcTimestamp::parse_rfc3339("2024-01-01T00:00:00Z")?;
    // Short values: the most quotes, and so the most escaping, per byte.
    let mark = |sequence: u64| -> Result<AccountMark, LabError> {
        let (zero, hundred) = (Decimal::ZERO, Decimal::from(100));
        Ok(AccountMark {
            context: EventContext {
                run_id: run_id.clone(),
                model_id: model_id.clone(),
                market: MarketId::parse_upbit("KRW-XRP")?,
                event_seq: sequence,
                accounting_event_time: at,
            },
            kind: MarkKind::ExecutionClose,
            state: AccountState {
                cash_total: QuoteAmount::new(hundred)?,
                cash_free: QuoteAmount::new(hundred)?,
                cash_reserved: QuoteAmount::new(zero)?,
                qty: AssetQuantity::new(zero)?,
                price_basis: QuoteAmount::new(zero)?,
                gross_realized: SignedAmount::new(zero)?,
                cumulative_fees: QuoteAmount::new(zero)?,
            },
            mark_price: PriceKrw::new(Decimal::ONE)?,
            source_bar_id: ObservationId::new(format!("bar-{sequence}"))?,
            position_value: QuoteAmount::new(zero)?,
            gross_unrealized: SignedAmount::new(zero)?,
            equity: QuoteAmount::new(hundred)?,
            target_weight: Weight::new(zero)?,
            actual_weight: Weight::new(zero)?,
            peak_equity: QuoteAmount::new(hundred)?,
            drawdown: Weight::new(zero)?,
        })
    };
    let mut chart = backcraft_storage::storage::EquityChartProjection {
        run_id: run_id.clone(),
        model_id: model_id.clone(),
        total_count: 1_000_000,
        records: Vec::new(),
        sample_count: 0,
        sampled: true,
        byte_budget_limited: true,
    };
    let grow_to = |chart: &mut backcraft_storage::storage::EquityChartProjection,
                   bytes: usize|
     -> Result<(), Box<dyn std::error::Error>> {
        loop {
            let next = u64::try_from(chart.records.len())? + 1;
            chart.records.push(mark(next)?);
            chart.sample_count = next;
            if serde_json::to_vec(&*chart)?.len() > bytes {
                return Ok(());
            }
        }
    };
    grow_to(&mut chart, STORAGE_PROJECTION_BYTES)?;
    chart.records.pop();
    chart.sample_count -= 1;
    assert!(serde_json::to_vec(&chart)?.len() <= STORAGE_PROJECTION_BYTES);

    let request_id = rmcp::model::RequestId::Number(17);
    let wire_bytes = |result: &CallToolResult| -> Result<usize, serde_json::Error> {
        Ok(serde_json::to_vec(&rmcp::model::JsonRpcResponse {
            jsonrpc: rmcp::model::JsonRpcVersion2_0,
            id: request_id.clone(),
            result,
        })?
        .len())
    };
    let saturated = equity_chart_result(Ok(chart.clone()))?;
    assert_ne!(saturated.is_error, Some(true));
    let saturated_bytes = wire_bytes(&saturated)?;
    assert!(
        saturated_bytes <= crate::transport::MAX_RESPONSE_BYTES,
        "{saturated_bytes} encoded bytes exceed the transport cap"
    );

    grow_to(&mut chart, crate::transport::MAX_RESPONSE_BYTES)?;
    let over = equity_chart_result(Ok(chart))?;
    assert_eq!(over.is_error, Some(true));
    assert!(result_text(over).starts_with("RESOURCE_LIMIT"));
    Ok(())
}

#[test]
fn ledger_projection_preserves_page_metadata_cost_units_and_open_exit()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::contracts::{EpisodeStatus, Page, QueryCursor};
    let nonce = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let root = std::env::temp_dir().join(format!(
        "backcraft-projection-{}-{nonce}",
        std::process::id()
    ));
    let store = backcraft_storage::storage::Store::open(&root)?;
    let outcome = (|| {
        let bundle = backcraft_reporting::reporting::test_support::policy_fixture();
        let model = &bundle.models[0];
        let fill = model.fills[0].clone();
        let fill_page = Page {
            records: vec![fill.clone()],
            returned_count: 1,
            total_count: 3,
            next_cursor: Some(QueryCursor {
                model_id: model.model_id.clone(),
                offset: 1,
            }),
            truncated_reason: Some("LIMIT".into()),
        };
        let mut expected = serde_json::to_value(&fill_page)?;
        let record = &mut expected["records"][0];
        record["price_cost_attribution_unit"] = serde_json::json!("KRW_PER_BASE_UNIT");
        record["price_difference_per_unit"] = serde_json::to_value(fill.price_cost_attribution)?;
        record["embedded_price_cost_quote"] = serde_json::to_value(
            backcraft_reporting::reporting::fill_price_cost_quote(&fill)?,
        )?;
        record["embedded_price_cost_quote_unit"] = serde_json::json!("KRW");
        assert_eq!(
            result_page_value(&store, ResultPage::Fills(fill_page))?,
            serde_json::json!({"section":"fills", "page":expected})
        );

        let mut episode = model.episodes[0].clone();
        episode.status = EpisodeStatus::Open;
        episode.closed_at = None;
        episode.exit_reason = None;
        let episode_page = Page {
            records: vec![episode],
            returned_count: 1,
            total_count: 1,
            next_cursor: None,
            truncated_reason: None,
        };
        let mut expected = serde_json::to_value(&episode_page)?;
        expected["records"][0]["exit_reason_meaning"] =
            serde_json::json!("EXECUTION_RESULT_LEGACY_NAME");
        expected["records"][0]["exit_details"] = serde_json::json!({
            "execution_result":null, "closing_signal_id":null, "strategy_exit_reasons":[],
        });
        assert_eq!(
            result_page_value(&store, ResultPage::Episodes(episode_page))?,
            serde_json::json!({"section":"episodes", "page":expected})
        );
        Ok::<(), LabError>(())
    })();
    store.close()?;
    std::fs::remove_dir_all(root)?;
    outcome?;
    Ok(())
}
