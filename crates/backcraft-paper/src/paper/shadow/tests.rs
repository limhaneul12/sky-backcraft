use super::*;
use backcraft_contracts::policy::{
    BoolExpr, CompareOp, NumericExpr, PolicyIndicator, PolicyIndicatorKind, PolicyRule,
    PolicySignalExpiry, PolicyTarget, RulesProgram,
};
use backcraft_contracts::{
    AssetQuantity, BasisPoints, CandleRecord, CostPolicy, ExecutionPolicy, MarketId, ObservationId,
    PaperMarketRuleScenario, PolicyDefinition, PolicyOrigin, PolicyProgram, PolicyRevisionId,
    PolicyRevisionRef, PriceKrw, QuoteAmount, StrategyKind, TickBand, Weight, observation_digest,
};

fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("valid test timestamp")
}

fn source(open: &str, available_at: &str) -> Result<PaperShadowSourceObservation, LabError> {
    let open_time = time(open);
    let price = PriceKrw::new(Decimal::from(100))?;
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval: CandleInterval::H1,
        open_time_utc: open_time,
        close_time_utc: UtcTimestamp(open_time.0 + CandleInterval::H1.duration()),
        open: price,
        high: price,
        low: price,
        close: price,
        volume: AssetQuantity::new(Decimal::ONE)?,
        quote_turnover: QuoteAmount::new(Decimal::from(100))?,
        completed: true,
    };
    let digest = observation_digest(&candle)?;
    Ok(PaperShadowSourceObservation {
        observation: CandleObservation {
            id: ObservationId::from_seed(digest.as_str()),
            candle,
            content_digest: digest,
            raw_object_ids: Vec::new(),
            constituent_ids: Vec::new(),
        },
        available_at: time(available_at),
    })
}

fn checkpoint(started_at: UtcTimestamp) -> Result<PaperMarketCheckpoint, LabError> {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "shadow point-in-time fixture".into(),
        description: "SYNTHETIC_TEST_ONLY".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                indicators: vec![PolicyIndicator {
                    id: "close".into(),
                    indicator: PolicyIndicatorKind::Close,
                    source_interval: None,
                    source_market: None,
                }],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "always_long".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator { id: "close".into() },
                        right: NumericExpr::Constant { value: 0.0 },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 1.0 },
                    },
                }],
                fallback: PolicyTarget::Weight {
                    value: NumericExpr::Constant { value: 0.0 },
                },
                signal_expiry: PolicySignalExpiry::EndOfRange,
                condition_roles: Vec::new(),
            },
        },
    };
    let policy = FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: backcraft_contracts::PolicyId::new("policy-shadow-pit")?,
            revision_id: PolicyRevisionId::new("revision-shadow-pit")?,
            definition_digest: ContentHash::of_value(&definition)?,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    };
    let zero = BasisPoints::new(Decimal::ZERO)?;
    PaperMarketCheckpoint::new(
        &PaperSessionId::from_seed("shadow-pit"),
        MarketId::parse_upbit("KRW-BTC")?,
        &policy,
        CandleInterval::H1,
        CandleInterval::H1,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(Decimal::from(10_000))?,
        CostPolicy {
            buy_fee_bps: zero,
            sell_fee_bps: zero,
            maker_fee_bps: zero,
            half_spread_bps: zero,
            slippage_bps: zero,
            impact_bps: zero,
            assumption_label: "SYNTHETIC_TEST_ONLY".into(),
            dynamic: None,
        },
        PaperMarketRuleScenario::SimulatedScenario {
            min_notional: QuoteAmount::new(Decimal::ONE)?,
            quantity_step: AssetQuantity::new(Decimal::new(1, 2))?,
            ticks: vec![TickBand {
                lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                tick: PriceKrw::new(Decimal::ONE)?,
            }],
            assumption_label: "SYNTHETIC_TEST_ONLY".into(),
        },
        started_at,
    )
}

fn visible_closes(bars: &PaperSourceBars) -> Vec<UtcTimestamp> {
    bars.values()
        .flatten()
        .map(|bar| bar.candle.close_time_utc)
        .collect()
}

/// Warm-up admits a pre-start bar by its close time, but a post-start bar stays invisible to a
/// replayed step until it was persisted, to the millisecond.
#[test]
fn pre_start_warmup_uses_close_time_while_post_start_sources_keep_point_in_time()
-> Result<(), LabError> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    let candidate = checkpoint(started_at)?;
    let requirements = [(CandleInterval::H1, 2)];
    let pre_start_close = time("2026-10-01T00:00:00Z");
    let post_start_close = time("2026-10-01T01:00:00Z");
    let source_bars = BTreeMap::from([(
        CandleInterval::H1,
        vec![
            // Fetched at the session start, persisted after it.
            source("2026-09-30T23:00:00Z", "2026-10-01T00:00:01.500Z")?,
            // Persisted two seconds after its close.
            source("2026-10-01T00:00:00Z", "2026-10-01T01:00:02Z")?,
        ],
    )]);
    let visible = |decision_close, available_by, pre_start| {
        visible_closes(&source_bars_available_by(
            &source_bars,
            decision_close,
            available_by,
            started_at,
            &candidate,
            &requirements,
            pre_start,
        ))
    };

    assert_eq!(visible(started_at, started_at, true), vec![pre_start_close]);
    assert!(
        visible(post_start_close, time("2026-10-01T01:00:01.999Z"), false).is_empty(),
        "a post-start bar must not be visible before it was persisted"
    );
    assert_eq!(
        visible(post_start_close, time("2026-10-01T01:00:02Z"), false),
        vec![post_start_close]
    );
    Ok(())
}
