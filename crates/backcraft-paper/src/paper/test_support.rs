//! Fixtures shared by the paper tests and by the storage and runtime tests that
//! drive paper sessions.

#![expect(
    clippy::expect_used,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::must_use_candidate,
    clippy::panic,
    reason = "test fixtures fail loudly on malformed literals"
)]

use super::{
    AssetQuantity, BasisPoints, CandleInterval, CandleObservation, ContentHash, CostPolicy,
    Decimal, ExecutionPolicy, FrozenPolicyRevision, LabError, MarketId, ObservationId,
    PaperMarketCheckpoint, PaperMarketRuleScenario, PaperMarketSnapshot, PaperSessionId,
    PaperSourceBars, PolicyRevisionRef, PriceKrw, QuoteAmount, RequestId, SignalRecord, TickBand,
    UtcTimestamp, Weight, observation_digest,
};
use backcraft_contracts::{
    BoolExpr, CandleRecord, CompareOp, NumericExpr, PaperMarketStart, PaperSessionWrite,
    PolicyDefinition, PolicyId, PolicyIndicator, PolicyIndicatorKind, PolicyOrigin, PolicyProgram,
    PolicyRevisionId, PolicyRule, PolicySignalExpiry, PolicyTarget, RulesProgram, StrategyKind,
};

pub fn dec(value: &str) -> Decimal {
    value.parse().expect("valid decimal")
}

pub fn ts(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("valid timestamp")
}

pub fn candle_obs(
    _label: &str,
    market: &str,
    interval: CandleInterval,
    open_at: &str,
    open: &str,
    close: &str,
) -> CandleObservation {
    let open_time = ts(open_at);
    let close_time = UtcTimestamp(open_time.0 + interval.duration());
    let open_price = PriceKrw::new(dec(open)).expect("valid open");
    let close_price = PriceKrw::new(dec(close)).expect("valid close");
    let candle = CandleRecord {
        market: market.into(),
        interval,
        open_time_utc: open_time,
        close_time_utc: close_time,
        open: open_price,
        high: PriceKrw::new(open_price.get().max(close_price.get())).expect("valid high"),
        low: PriceKrw::new(open_price.get().min(close_price.get())).expect("valid low"),
        close: close_price,
        volume: AssetQuantity::new(dec("100")).expect("valid volume"),
        quote_turnover: QuoteAmount::new(dec("10000000")).expect("valid turnover"),
        completed: true,
    };
    let digest = observation_digest(&candle).expect("valid digest");
    CandleObservation {
        id: ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    }
}

pub fn candle_obs_at(
    id: &str,
    market: &str,
    interval: CandleInterval,
    open_at: UtcTimestamp,
    open: &str,
    close: &str,
) -> CandleObservation {
    let open_at = open_at.0.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    candle_obs(id, market, interval, &open_at, open, close)
}

pub fn constant_bars(
    prefix: &str,
    start_open: UtcTimestamp,
    count: usize,
    interval: CandleInterval,
    price: &str,
) -> Vec<CandleObservation> {
    (0..count)
        .map(|index| {
            candle_obs_at(
                &format!("{prefix}-{index}"),
                "KRW-BTC",
                interval,
                UtcTimestamp(
                    start_open.0
                        + interval.duration()
                            * i32::try_from(index).expect("fixture count fits i32"),
                ),
                price,
                price,
            )
        })
        .collect()
}

pub fn zero_cost_policy() -> CostPolicy {
    let zero = BasisPoints::new(Decimal::ZERO).expect("zero bps");
    CostPolicy {
        buy_fee_bps: zero,
        sell_fee_bps: zero,
        maker_fee_bps: zero,
        half_spread_bps: zero,
        slippage_bps: zero,
        impact_bps: zero,
        assumption_label: "zero cost test".into(),
        dynamic: None,
    }
}

pub fn simple_rules() -> PaperMarketRuleScenario {
    PaperMarketRuleScenario::SimulatedScenario {
        min_notional: QuoteAmount::new(dec("10")).expect("min notional"),
        quantity_step: AssetQuantity::new(dec("0.1")).expect("step"),
        ticks: vec![TickBand {
            lower_bound: QuoteAmount::new(dec("0")).expect("lower"),
            tick: PriceKrw::new(dec("1")).expect("tick"),
        }],
        assumption_label: "SIMULATED_SCENARIO test rules".into(),
    }
}

pub fn mtf_rules_revision() -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: "paper_mtf_source_gate".into(),
        description: "SYNTHETIC_TEST_ONLY H1 source gate for M1 paper decisions".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![
                    PolicyIndicator {
                        id: "h1_fast".into(),
                        indicator: PolicyIndicatorKind::Ema {
                            window: 2,
                            series: backcraft_contracts::PolicySeries::Close,
                        },
                        source_interval: Some(CandleInterval::H1),
                        source_market: None,
                    },
                    PolicyIndicator {
                        id: "h1_slow".into(),
                        indicator: PolicyIndicatorKind::Ema {
                            window: 3,
                            series: backcraft_contracts::PolicySeries::Close,
                        },
                        source_interval: Some(CandleInterval::H1),
                        source_market: None,
                    },
                ],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "h1_gate".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator {
                            id: "h1_fast".into(),
                        },
                        right: NumericExpr::Indicator {
                            id: "h1_slow".into(),
                        },
                    },
                    target: PolicyTarget::Hold,
                }],
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    };
    let definition_digest = ContentHash::of_value(&definition).expect("definition digest");
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new("policy-paper-mtf").expect("policy id"),
            revision_id: PolicyRevisionId::new("policy-paper-mtf-r1").expect("revision id"),
            definition_digest,
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    }
}

pub fn mtf_checkpoint(
    session_id: &PaperSessionId,
    started_at: UtcTimestamp,
) -> Result<PaperMarketCheckpoint, LabError> {
    PaperMarketCheckpoint::new(
        session_id,
        MarketId::parse_upbit("KRW-BTC")?,
        &mtf_rules_revision(),
        CandleInterval::M1,
        CandleInterval::M1,
        0,
        ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        QuoteAmount::new(dec("1000000"))?,
        zero_cost_policy(),
        simple_rules(),
        started_at,
    )
}

pub fn rules_revision_with_indicators(
    policy_id: &str,
    revision_id: &str,
    name: &str,
    indicators: Vec<PolicyIndicator>,
) -> FrozenPolicyRevision {
    let definition = PolicyDefinition {
        schema_version: "1.0".into(),
        name: name.into(),
        description: "SYNTHETIC_TEST_ONLY paper source-feed fixture".into(),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators,
                states: Vec::new(),
                rules: Vec::new(),
                fallback: PolicyTarget::Hold,
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    };
    FrozenPolicyRevision {
        reference: PolicyRevisionRef {
            policy_id: PolicyId::new(policy_id).expect("policy id"),
            revision_id: PolicyRevisionId::new(revision_id).expect("revision id"),
            definition_digest: ContentHash::of_value(&definition).expect("definition digest"),
        },
        revision_number: 1,
        parent_revision_id: None,
        family: StrategyKind::Other,
        origin: PolicyOrigin::User,
        definition,
    }
}

pub fn mtf_start_write(
    request_id: &str,
    policy_ref: PolicyRevisionRef,
) -> Result<PaperSessionWrite, LabError> {
    paper_start_write_for_interval(request_id, policy_ref, CandleInterval::M1, "KRW-BTC")
}

pub fn paper_start_write_for_interval(
    request_id: &str,
    policy_ref: PolicyRevisionRef,
    interval: CandleInterval,
    market: &str,
) -> Result<PaperSessionWrite, LabError> {
    Ok(PaperSessionWrite::Start {
        request_id: RequestId::new(request_id)?,
        policy_ref,
        decision_interval: interval,
        execution_resolution: interval,
        latency_ms: 0,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        orderbook_execution: None,
        protection: None,
        markets: vec![PaperMarketStart {
            market: MarketId::parse_upbit(market)?,
            initial_cash: QuoteAmount::new(dec("1000000"))?,
            costs: zero_cost_policy(),
            market_rules: simple_rules(),
        }],
    })
}

/// Same-market source map for the KRW-BTC checkpoint fixtures.
pub fn btc_sources<const N: usize>(
    streams: [(CandleInterval, Vec<CandleObservation>); N],
) -> PaperSourceBars {
    let btc = MarketId::parse_upbit("KRW-BTC").expect("valid market");
    streams
        .into_iter()
        .map(|(interval, rows)| ((btc.clone(), interval), rows))
        .collect()
}

pub fn h1_history(
    prefix: &str,
    first_open: UtcTimestamp,
    closes: &[&str],
) -> Vec<CandleObservation> {
    closes
        .iter()
        .enumerate()
        .map(|(index, close)| {
            candle_obs_at(
                &format!("{prefix}-{index}"),
                "KRW-BTC",
                CandleInterval::H1,
                UtcTimestamp(
                    first_open.0
                        + CandleInterval::H1.duration()
                            * i32::try_from(index).expect("fixture count fits i32"),
                ),
                close,
                close,
            )
        })
        .collect()
}

pub struct PaperFeedTestRoot(pub std::path::PathBuf);

impl PaperFeedTestRoot {
    pub fn new() -> Result<Self, std::io::Error> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(std::io::Error::other)?
            .as_nanos();
        let root = std::env::temp_dir().join(format!(
            "backcraft-paper-feed-recovery-{}-{nonce}",
            std::process::id()
        ));
        std::fs::create_dir(&root)?;
        Ok(Self(root))
    }
}

impl Drop for PaperFeedTestRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

pub fn test_require(
    condition: bool,
    message: impl Into<String>,
) -> Result<(), Box<dyn std::error::Error>> {
    if condition {
        Ok(())
    } else {
        Err(std::io::Error::other(message.into()).into())
    }
}

pub fn test_require_eq<T: std::fmt::Debug + PartialEq>(
    expected: &T,
    actual: &T,
    label: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if expected == actual {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("{label}: expected {expected:?}, got {actual:?}")).into())
    }
}

pub fn paper_economic_snapshot(
    market: &PaperMarketSnapshot,
) -> Result<serde_json::Value, serde_json::Error> {
    serde_json::to_value((
        market.cash_total,
        market.cash_free,
        market.cash_reserved,
        market.quantity,
        market.realized_pnl,
        market.total_fees,
        market.signal_count,
        market.fill_count,
    ))
}

pub fn source_ref_indicator(
    id: &str,
    indicator: PolicyIndicatorKind,
    source_interval: Option<CandleInterval>,
    source_market: Option<&str>,
) -> PolicyIndicator {
    PolicyIndicator {
        id: id.into(),
        indicator,
        source_interval,
        source_market: source_market.map(|code| MarketId::parse_upbit(code).expect("valid market")),
    }
}

/// KRW-XRP M15 decisions gated by KRW-BTC H1 SMA(2) > 150, the fixture of
/// `research::cross_market_tests::cross_market_backtest_enforces_strict_causality_pit_invariance_and_fail_closed_admission`.
pub fn btc_regime_filter_revision() -> FrozenPolicyRevision {
    let mut revision = rules_revision_with_indicators(
        "xrp-btc-filter",
        "xrp-btc-filter-rev1",
        "xrp_with_btc_h1_filter",
        vec![
            source_ref_indicator("xrp_close", PolicyIndicatorKind::Close, None, None),
            source_ref_indicator(
                "btc_h1_sma2",
                PolicyIndicatorKind::Sma {
                    window: 2,
                    series: backcraft_contracts::PolicySeries::Close,
                },
                Some(CandleInterval::H1),
                Some("KRW-BTC"),
            ),
        ],
    );
    let PolicyProgram::Rules { program } = &mut revision.definition.program;
    program.rules = vec![PolicyRule {
        id: "btc_regime_long".into(),
        condition: BoolExpr::Compare {
            comparison: CompareOp::Gt,
            left: NumericExpr::Indicator {
                id: "btc_h1_sma2".into(),
            },
            right: NumericExpr::Constant { value: 150.0 },
        },
        target: PolicyTarget::Weight {
            value: NumericExpr::Constant { value: 1.0 },
        },
    }];
    program.fallback = PolicyTarget::Weight {
        value: NumericExpr::Constant { value: 0.0 },
    };
    revision.family = StrategyKind::Other;
    revision.reference.definition_digest =
        ContentHash::of_value(&revision.definition).expect("definition digest");
    revision
}

pub fn contiguous_bars(
    market: &str,
    interval: CandleInterval,
    first_open: UtcTimestamp,
    closes: &[&str],
) -> Vec<CandleObservation> {
    closes
        .iter()
        .enumerate()
        .map(|(index, close)| {
            let offset =
                interval.duration() * i32::try_from(index).expect("fixture count fits i32");
            candle_obs_at(
                &format!("{market}-{interval:?}-{index}"),
                market,
                interval,
                UtcTimestamp(first_open.0 + offset),
                close,
                close,
            )
        })
        .collect()
}

pub fn policy_value(signal: &SignalRecord, id: &str) -> f64 {
    signal
        .indicators
        .policy_values
        .iter()
        .find(|value| value.id == id)
        .unwrap_or_else(|| panic!("signal at {} lacks {id}", signal.signal_time))
        .value
}
