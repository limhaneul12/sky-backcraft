use super::tests::fixture;
use crate::reporting::debrief::project_automation_debrief;
use backcraft_contracts::{
    AlexandriaDebriefReceipt, AssetQuantity, AutomationDailyDebriefCompleteness,
    AutomationSessionMode, ContentHash, DebriefEquityAssetEvidence, DebriefEquityMarkBasis,
    DebriefEquityObservation, ObservationId, PriceKrw, QuoteAmount, UtcTimestamp,
    alexandria_daily_debrief_logical_key,
};
use rust_decimal::Decimal;

fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("fixture timestamp")
}

fn amount(value: &str) -> QuoteAmount {
    QuoteAmount::new(Decimal::from_str_exact(value).expect("fixture decimal"))
        .expect("valid quote amount")
}

fn quote_asset(quantity: &str) -> DebriefEquityAssetEvidence {
    DebriefEquityAssetEvidence {
        currency: "KRW".into(),
        quantity: AssetQuantity::new(Decimal::from_str_exact(quantity).expect("quantity"))
            .expect("valid quantity"),
        mark_basis: Some(DebriefEquityMarkBasis::QuoteCurrencyParity),
        mark_price_krw: Some(PriceKrw::new(Decimal::ONE).expect("parity")),
        mark_close_at_utc: None,
        mark_observation_id: None,
        mark_content_digest: None,
        value_krw: Some(amount(quantity)),
        unavailable_reason: None,
    }
}

fn zero_asset(currency: &str) -> DebriefEquityAssetEvidence {
    DebriefEquityAssetEvidence {
        currency: currency.into(),
        quantity: AssetQuantity::new(Decimal::ZERO).expect("zero quantity"),
        mark_basis: Some(DebriefEquityMarkBasis::ZeroBalance),
        mark_price_krw: None,
        mark_close_at_utc: None,
        mark_observation_id: None,
        mark_content_digest: None,
        value_krw: Some(amount("0")),
        unavailable_reason: None,
    }
}

fn marked_asset(
    currency: &str,
    quantity: &str,
    price: u32,
    mark_at: UtcTimestamp,
    mark_id: ObservationId,
    mark_digest: ContentHash,
) -> DebriefEquityAssetEvidence {
    let quantity = Decimal::from_str_exact(quantity).expect("quantity");
    let price = Decimal::from(price);
    DebriefEquityAssetEvidence {
        currency: currency.into(),
        quantity: AssetQuantity::new(quantity).expect("valid quantity"),
        mark_basis: Some(DebriefEquityMarkBasis::FinalizedCandleClose),
        mark_price_krw: Some(PriceKrw::new(price).expect("mark")),
        mark_close_at_utc: Some(mark_at),
        mark_observation_id: Some(mark_id),
        mark_content_digest: Some(mark_digest),
        value_krw: Some(QuoteAmount::new(quantity * price).expect("mark value")),
        unavailable_reason: None,
    }
}

fn equity(
    sequence: u64,
    observed_at_utc: UtcTimestamp,
    assets: Vec<DebriefEquityAssetEvidence>,
    total: &str,
) -> DebriefEquityObservation {
    DebriefEquityObservation {
        account_identity: "mock:upbit-default".into(),
        mode: AutomationSessionMode::Mock,
        snapshot_sequence: sequence,
        observed_at_utc,
        recorded_at_utc: observed_at_utc,
        balances_digest: ContentHash::of_value(&assets).expect("balance digest"),
        equity_krw: Some(amount(total)),
        unavailable_reason: None,
        assets,
    }
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one boundary fixture proves late receipt inclusion, balance reconciliation and receipt fencing"
)]
fn historical_debrief_counts_late_receipt_and_binds_idempotent_digest_to_day_facts() {
    let mut snapshot = fixture();
    let day = "2026-01-01";
    let (day_start, day_end) =
        crate::reporting::metrics::kst_day_utc_bounds(day).expect("KST bounds");
    snapshot.fills[0].recorded_at_utc = time("2026-01-01T16:00:00Z");

    let mut closing_mark = snapshot.candles.last().expect("fixture candle").clone();
    closing_mark.candle.open_time_utc = UtcTimestamp(day_end.0 - chrono::Duration::hours(1));
    closing_mark.candle.close_time_utc = day_end;
    closing_mark.candle.open = PriceKrw::new(Decimal::from(140)).expect("open");
    closing_mark.candle.high = PriceKrw::new(Decimal::from(140)).expect("high");
    closing_mark.candle.low = PriceKrw::new(Decimal::from(140)).expect("low");
    closing_mark.candle.close = PriceKrw::new(Decimal::from(140)).expect("close");
    closing_mark.content_digest =
        backcraft_contracts::observation_digest(&closing_mark.candle).expect("mark digest");
    closing_mark.id = ObservationId::from_seed(closing_mark.content_digest.as_str());
    let closing_mark_id = closing_mark.id.clone();
    let closing_mark_digest = closing_mark.content_digest.clone();
    snapshot.candles.push(closing_mark);

    let opening = equity(
        1,
        day_start,
        vec![quote_asset("1000"), zero_asset("BTC")],
        "1000",
    );
    let closing = equity(
        2,
        day_end,
        vec![
            quote_asset("946.5"),
            marked_asset(
                "BTC",
                "1",
                140,
                day_end,
                closing_mark_id,
                closing_mark_digest,
            ),
        ],
        "1086.5",
    );
    let as_of = time("2026-01-01T20:00:00Z");
    let report = project_automation_debrief(
        &snapshot,
        "mock:upbit-default",
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        None,
    )
    .expect("historical debrief");
    assert_eq!(report.executed_fill_count, 3);
    assert_eq!(report.late_received_fill_count, 1);
    assert_eq!(
        report.intraday_realized_pnl_krw.expect("realized").get(),
        Decimal::new(475, 1)
    );
    assert_eq!(
        report.intraday_net_pnl_krw.expect("net PnL").get(),
        Decimal::new(865, 1)
    );
    assert_eq!(
        report.intraday_fees_krw.expect("fees").get(),
        Decimal::new(35, 1)
    );
    assert_eq!(
        report
            .account_equity_change_krw
            .expect("equity change")
            .get(),
        Decimal::new(865, 1)
    );
    assert_eq!(report.balance_reconciled, Some(true));
    assert_eq!(
        report.completeness,
        AutomationDailyDebriefCompleteness::CompleteWithTrades
    );

    let mut receipt = AlexandriaDebriefReceipt {
        mode: AutomationSessionMode::Mock,
        account_identity: "mock:upbit-default".into(),
        kst_date: day.into(),
        logical_key: alexandria_daily_debrief_logical_key("mock:upbit-default", day)
            .expect("logical key"),
        source_digest: report.source_digest.clone(),
        note_id: "alexandria-note-1".into(),
        note_content_hash: ContentHash::of_bytes(b"stored daily note"),
        canonical_identity_resolved: Some(true),
        source_readable: Some(true),
        indexed: Some(true),
        duplicate_safe: Some(true),
        vector_indexed: None,
        graph_linked: None,
        temporal_linked: None,
        provider_verified_at_utc: Some(time("2026-01-01T17:00:00Z")),
        observed_at_utc: as_of,
    };
    let with_receipt = project_automation_debrief(
        &snapshot,
        "mock:upbit-default",
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        Some(&receipt),
    )
    .expect("matching receipt");
    assert_eq!(with_receipt.alexandria_receipt, Some(receipt.clone()));

    let later_readback = project_automation_debrief(
        &snapshot,
        "mock:upbit-default",
        day,
        time("2026-01-01T21:00:00Z"),
        Some(&opening),
        Some(&closing),
        None,
    )
    .expect("repeat readback");
    assert_eq!(later_readback.source_digest, report.source_digest);

    receipt.source_digest = ContentHash::of_bytes(b"different daily facts");
    let mismatched = project_automation_debrief(
        &snapshot,
        "mock:upbit-default",
        day,
        as_of,
        Some(&opening),
        Some(&closing),
        Some(&receipt),
    )
    .expect("stale receipt remains partial evidence");
    assert!(mismatched.alexandria_receipt.is_none());
    assert!(mismatched.unavailable_reasons.contains(
        &backcraft_contracts::AutomationDailyDebriefUnavailableReason::NoMatchingAlexandriaReceipt
    ));
}
