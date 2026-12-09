//! Shadow warm-up parity: a candidate replayed against a saved PAPER session must decide exactly
//! as a live session running that candidate over the same published bars.

use super::*;
use crate::storage::{RawObjectInput, Store};
use backcraft_contracts::{
    AssetQuantity, BasisPoints, BoolExpr, CandleRecord, CompareOp, CostPolicy, ExecutionPolicy,
    MarketDataOrigin, MarketId, NumericExpr, PaperMarketRuleScenario, PaperMarketStart,
    PaperSessionId, PaperSessionView, PaperSessionWrite, PaperShadowReport, PolicyDefinition,
    PolicyIndicator, PolicyIndicatorKind, PolicyProgram, PolicyRevisionRef, PolicyRule,
    PolicySignalExpiry, PolicyTarget, PolicyWrite, PriceKrw, QuoteAmount, RequestId, RulesProgram,
    StrategyKind, StrategySpec, TickBand, UtcTimestamp, Weight, observation_digest,
};
use chrono::Duration;
use rust_decimal::Decimal;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static ROOT_SEQUENCE: AtomicU64 = AtomicU64::new(0);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new(label: &str) -> Result<Self, std::io::Error> {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-shadow-warmup-{label}-{}-{}",
            std::process::id(),
            ROOT_SEQUENCE.fetch_add(1, Ordering::Relaxed),
        ));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn time(value: &str) -> UtcTimestamp {
    UtcTimestamp::parse_rfc3339(value).expect("valid test timestamp")
}

fn after(at: UtcTimestamp, duration: Duration) -> UtcTimestamp {
    UtcTimestamp(at.0 + duration)
}

/// The hour slot `index` hours after 2026-10-01T00:00Z.
fn hour(index: i64) -> UtcTimestamp {
    after(time("2026-10-01T00:00:00Z"), Duration::hours(index))
}

fn bar(
    interval: CandleInterval,
    open_time: UtcTimestamp,
    price: i64,
) -> Result<CandleObservation, LabError> {
    let close = PriceKrw::new(Decimal::from(price))?;
    let candle = CandleRecord {
        market: "KRW-BTC".into(),
        interval,
        open_time_utc: open_time,
        close_time_utc: after(open_time, interval.duration()),
        open: close,
        high: PriceKrw::new(Decimal::from(price + 1))?,
        low: PriceKrw::new(Decimal::from(price - 1))?,
        close,
        volume: AssetQuantity::new(Decimal::from(1_000))?,
        quote_turnover: QuoteAmount::new(Decimal::from(100_000))?,
        completed: true,
    };
    let digest = observation_digest(&candle)?;
    Ok(CandleObservation {
        id: backcraft_contracts::ObservationId::from_seed(digest.as_str()),
        candle,
        content_digest: digest,
        raw_object_ids: Vec::new(),
        constituent_ids: Vec::new(),
    })
}

/// H1 bars for the given hour slots; the price varies so breakouts and averages move.
fn hourly(slots: impl IntoIterator<Item = i64>) -> Result<Vec<CandleObservation>, LabError> {
    slots
        .into_iter()
        .map(|slot| {
            bar(
                CandleInterval::H1,
                hour(slot),
                100 + (slot.rem_euclid(4) * 7),
            )
        })
        .collect()
}

/// M15 bars covering the hour slots `[from, to)`.
fn quarter_hourly(from: i64, to: i64) -> Result<Vec<CandleObservation>, LabError> {
    (from * 4..to * 4)
        .map(|quarter| {
            bar(
                CandleInterval::M15,
                after(hour(0), Duration::minutes(15 * quarter)),
                104 + (quarter.rem_euclid(5) * 3),
            )
        })
        .collect()
}

/// H4 bars for the four-hour slots opening at hours `[from, to)` (multiples of four).
fn four_hourly(from: i64, to: i64) -> Result<Vec<CandleObservation>, LabError> {
    (from.div_euclid(4)..to.div_euclid(4))
        .map(|slot| {
            bar(
                CandleInterval::H4,
                hour(slot * 4),
                103 + slot.rem_euclid(3) * 5,
            )
        })
        .collect()
}

fn session_start(
    request_id: &str,
    policy_ref: PolicyRevisionRef,
) -> Result<PaperSessionWrite, LabError> {
    let zero = BasisPoints::new(Decimal::ZERO)?;
    Ok(PaperSessionWrite::Start {
        request_id: RequestId::new(request_id)?,
        policy_ref,
        decision_interval: CandleInterval::H1,
        execution_resolution: CandleInterval::H1,
        latency_ms: 0,
        execution: ExecutionPolicy::NextBarOpen {
            participation_cap: Weight::new(Decimal::ONE)?,
        },
        markets: vec![PaperMarketStart {
            market: MarketId::parse_upbit("KRW-BTC")?,
            initial_cash: QuoteAmount::new(Decimal::from(10_000))?,
            costs: CostPolicy {
                buy_fee_bps: BasisPoints::new(Decimal::from(10))?,
                sell_fee_bps: BasisPoints::new(Decimal::from(10))?,
                maker_fee_bps: zero,
                half_spread_bps: zero,
                slippage_bps: zero,
                impact_bps: zero,
                assumption_label: "SYNTHETIC_TEST_ONLY shadow warm-up costs".into(),
                dynamic: None,
            },
            market_rules: PaperMarketRuleScenario::SimulatedScenario {
                min_notional: QuoteAmount::new(Decimal::ONE)?,
                quantity_step: AssetQuantity::new(Decimal::new(1, 2))?,
                ticks: vec![TickBand {
                    lower_bound: QuoteAmount::new(Decimal::ZERO)?,
                    tick: PriceKrw::new(Decimal::ONE)?,
                }],
                assumption_label: "SYNTHETIC_TEST_ONLY shadow warm-up rules".into(),
            },
        }],
    })
}

fn breakout_candidate() -> PolicyDefinition {
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: "Shadow breakout candidate".into(),
        description: "SYNTHETIC_TEST_ONLY S2 breakout needing three pre-start H1 bars".into(),
        program: PolicyProgram::Builtin {
            strategy: StrategySpec::S2 {
                entry_length: 3,
                exit_length: 2,
            },
        },
    }
}

/// H1 decisions (SMA 4: three pre-start bars) gated by an M15 SMA 10 source stream.
fn multi_interval_candidate() -> PolicyDefinition {
    source_sma_candidate(CandleInterval::M15, 10)
}

/// Weight 1 while the H1 SMA(4) is above an SMA over `source_interval` bars, else weight 0.
fn source_sma_candidate(source_interval: CandleInterval, source_window: usize) -> PolicyDefinition {
    let indicator = |id: &str, window, source_interval| PolicyIndicator {
        id: id.into(),
        indicator: PolicyIndicatorKind::Sma { window },
        source_interval,
        source_market: None,
    };
    PolicyDefinition {
        schema_version: "1.0".into(),
        name: format!("Shadow {source_interval:?} source candidate"),
        description: format!("SYNTHETIC_TEST_ONLY H1 SMA against a {source_interval:?} SMA source"),
        program: PolicyProgram::Rules {
            program: RulesProgram {
                condition_roles: Vec::new(),
                indicators: vec![
                    indicator("h1_sma", 4, None),
                    indicator("source_sma", source_window, Some(source_interval)),
                ],
                states: Vec::new(),
                rules: vec![PolicyRule {
                    id: "h1_above_m15".into(),
                    condition: BoolExpr::Compare {
                        comparison: CompareOp::Gt,
                        left: NumericExpr::Indicator {
                            id: "h1_sma".into(),
                        },
                        right: NumericExpr::Indicator {
                            id: "source_sma".into(),
                        },
                    },
                    target: PolicyTarget::Weight {
                        value: NumericExpr::Constant { value: 1.0 },
                    },
                }],
                fallback: PolicyTarget::Weight {
                    value: NumericExpr::Constant { value: 0.0 },
                },
                signal_expiry: PolicySignalExpiry::EndOfRange,
            },
        },
    }
}

/// One provider poll with a single page: the reconcile's `now` is `at`, captured before the
/// fetch, so the page is fetched and persisted a little later, as `poll_due_paper_markets` does.
struct Batch {
    at: UtcTimestamp,
    bars: Vec<CandleObservation>,
}

/// What reaches the store, in order.
enum Step {
    /// `poll_due_paper_markets` at `now = at`: a reconcile of what is already stored, then one
    /// page per entry fetched in `(market, interval)` order, each stamped when it is published
    /// (250 ms apart), then a reconcile of those pages at the same `now`.
    Poll {
        at: UtcTimestamp,
        pages: Vec<Vec<CandleObservation>>,
    },
    /// A write outside any poll (feed recovery or a collection job): stored at `at`, with no
    /// reconcile.
    Write {
        at: UtcTimestamp,
        bars: Vec<CandleObservation>,
    },
}

impl From<Batch> for Step {
    fn from(batch: Batch) -> Self {
        Self::Poll {
            at: batch.at,
            pages: vec![batch.bars],
        }
    }
}

/// A `BuyAndHold` baseline session and a live session running the candidate, both started at
/// `started_at` and reconciled through the same published batches.
struct LivePair {
    _root: TestRoot,
    store: Store,
    baseline: PaperSessionView,
    baseline_ref: PolicyRevisionRef,
    candidate_ref: PolicyRevisionRef,
    live_candidate: PaperSessionId,
}

fn live_pair(
    label: &str,
    started_at: UtcTimestamp,
    candidate: PolicyDefinition,
    batches: Vec<Batch>,
) -> Result<LivePair, Box<dyn std::error::Error>> {
    live_pair_steps(
        label,
        started_at,
        candidate,
        batches.into_iter().map(Step::from).collect(),
    )
}

/// Publish one provider page stamped `fetched_at` / `persisted_at`, with its bars linked to it.
fn publish_page(
    store: &Store,
    label: &str,
    page: &mut [CandleObservation],
    fetched_at: UtcTimestamp,
    persisted_at: UtcTimestamp,
) -> Result<backcraft_contracts::RawObjectRef, LabError> {
    let published = store.publish_raw(RawObjectInput {
        source_url: "https://api.upbit.com/v1/candles/synthetic-shadow-warmup".into(),
        fetched_at,
        persisted_at,
        http_status: 200,
        remaining_req: Some("group=candle; sec=9".into()),
        origin: MarketDataOrigin::SyntheticTestOnly,
        body: format!("SYNTHETIC_TEST_ONLY shadow warm-up {label} page at {persisted_at}")
            .into_bytes(),
    })?;
    for bar in page.iter_mut() {
        bar.raw_object_ids = vec![published.object.id.clone()];
    }
    Ok(published.object)
}

fn live_pair_steps(
    label: &str,
    started_at: UtcTimestamp,
    candidate: PolicyDefinition,
    steps: Vec<Step>,
) -> Result<LivePair, Box<dyn std::error::Error>> {
    let root = TestRoot::new(label)?;
    let mut store = Store::open(&root.0)?;
    let seeded_at = time("2026-09-30T00:00:00Z");
    store.seed_builtin_policies_once(
        &backcraft_contracts::builtin_policy_definitions()?,
        seeded_at,
    )?;
    let baseline_ref = store
        .paper_start_options()?
        .policy_options
        .into_iter()
        .find(|option| option.family == StrategyKind::BuyAndHold)
        .ok_or("built-in BuyAndHold policy is missing")?
        .reference;
    let candidate_ref = store
        .write_policy(
            &PolicyWrite::Create {
                request_id: RequestId::new(format!("shadow-warmup-{label}"))?,
                definition: candidate,
            },
            seeded_at,
        )?
        .snapshot
        .reference;
    let baseline_id = store
        .paper_write(
            &session_start("shadow-warmup-baseline", baseline_ref.clone())?,
            started_at,
        )?
        .session
        .session_id;
    let live_candidate = store
        .paper_write(
            &session_start("shadow-warmup-live-candidate", candidate_ref.clone())?,
            started_at,
        )?
        .session
        .session_id;
    for step in steps {
        match step {
            Step::Poll { at, pages } => {
                store.reconcile_running_paper_sessions(&[], at)?;
                let mut fetched = Vec::new();
                for (offset, mut page) in (1_i64..).zip(pages) {
                    let persisted_at = after(at, Duration::milliseconds(250 * offset));
                    let fetched_at = after(persisted_at, Duration::milliseconds(-150));
                    let raw = publish_page(&store, label, &mut page, fetched_at, persisted_at)?;
                    fetched.push((raw, page));
                }
                store.reconcile_running_paper_sessions(&fetched, at)?;
            }
            Step::Write { at, mut bars } => {
                let raw = publish_page(&store, label, &mut bars, at, at)?;
                let transaction = store.connection.transaction().map_err(sql_error)?;
                crate::storage::insert_raw(&transaction, &raw)?;
                for bar in &bars {
                    crate::storage::insert_observation(&transaction, bar)?;
                }
                transaction.commit().map_err(sql_error)?;
            }
        }
    }
    let last_at = time("2026-10-02T00:00:00Z");
    let baseline = store.paper_get_session(&baseline_id, last_at)?.session;
    Ok(LivePair {
        _root: root,
        store,
        baseline,
        baseline_ref,
        candidate_ref,
        live_candidate,
    })
}

impl LivePair {
    fn shadow(&self) -> Result<PaperShadowReport, LabError> {
        let cutoff = self.baseline.markets[0]
            .last_finalized_candle_at
            .ok_or_else(|| LabError::Internal("baseline never decided".into()))?;
        let request = PaperShadowRequest {
            session_id: self.baseline.session_id.clone(),
            market: MarketId::parse_upbit("KRW-BTC")?,
            expected_session_sequence: self.baseline.sequence,
            expected_baseline_policy_ref: self.baseline_ref.clone(),
            candidate_policy_ref: self.candidate_ref.clone(),
            cutoff,
        };
        let plan =
            backcraft_paper::paper::shadow::prepare(self.store.paper_shadow_context(&request)?)?;
        backcraft_paper::paper::shadow::evaluate(self.store.paper_shadow_observations(plan)?)
    }

    /// Decisions the live candidate session recorded: `(decision cutoff, raw target)`.
    fn live_decisions(&self) -> Result<BTreeMap<UtcTimestamp, Weight>, LabError> {
        Ok(self
            .store
            .paper_list_events(&self.live_candidate, None, 100)?
            .items
            .iter()
            .flat_map(|event| &event.signals)
            .map(|signal| (signal.signal_time, signal.raw_target_weight))
            .collect())
    }

    /// The shadow decides at the same cutoffs, with the same targets, as the live session.
    fn assert_shadow_matches_live(&self) -> Result<(), Box<dyn std::error::Error>> {
        let live = self.live_decisions()?;
        assert!(!live.is_empty(), "the live candidate session must decide");
        let report = self.shadow()?;
        assert_eq!(
            report.differences.candidate_decisions,
            u64::try_from(live.len())?,
            "shadow {report:?} vs live {live:?}"
        );
        for difference in &report.decision_differences {
            assert_eq!(
                difference.candidate_target,
                live.get(&difference.decision_cutoff).copied(),
                "candidate target at {}",
                difference.decision_cutoff
            );
        }
        Ok(())
    }
}

/// Pre-start history the provider fetch stored 1.25 s after the start was recorded, then one
/// page per post-start hour persisted a second after its close.
fn late_pre_start_batches(
    started_at: UtcTimestamp,
    pre_start: Vec<CandleObservation>,
    post_start_hours: i64,
    with_m15: bool,
) -> Result<Vec<Batch>, LabError> {
    let mut batches = vec![Batch {
        at: after(started_at, Duration::milliseconds(1_250)),
        bars: pre_start,
    }];
    for slot in 0..post_start_hours {
        let mut bars = hourly([slot])?;
        if with_m15 {
            bars.extend(quarter_hourly(slot, slot + 1)?);
        }
        batches.push(Batch {
            at: after(hour(slot + 1), Duration::seconds(1)),
            bars,
        });
    }
    Ok(batches)
}

#[test]
fn shadow_warms_like_the_session_from_bars_persisted_after_the_start()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    let batches = late_pre_start_batches(started_at, hourly(-4..0)?, 5, false)?;
    live_pair("late", started_at, breakout_candidate(), batches)?.assert_shadow_matches_live()
}

#[test]
fn shadow_warms_like_the_session_when_one_poll_brings_history_and_the_first_bar()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    // The session waits through its start; one poll then delivers the pre-start history with
    // the first post-start bar, and the live session warms and decides in that reconcile.
    let mut first_poll = hourly(-4..0)?;
    first_poll.extend(hourly([0])?);
    let mut batches = vec![Batch {
        at: after(hour(1), Duration::seconds(1)),
        bars: first_poll,
    }];
    for slot in 1..5 {
        batches.push(Batch {
            at: after(hour(slot + 1), Duration::seconds(1)),
            bars: hourly([slot])?,
        });
    }
    live_pair("one-poll", started_at, breakout_candidate(), batches)?.assert_shadow_matches_live()
}

#[test]
fn shadow_admits_a_pre_start_bar_closing_exactly_at_the_start()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = hour(0);
    let batches = late_pre_start_batches(started_at, hourly(-3..0)?, 4, false)?;
    live_pair("exact-close", started_at, breakout_candidate(), batches)?
        .assert_shadow_matches_live()
}

#[test]
fn shadow_loads_the_pre_start_source_rows_the_session_loads()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    let mut pre_start = hourly(-6..0)?;
    pre_start.extend(quarter_hourly(-6, 0)?);
    let batches = late_pre_start_batches(started_at, pre_start, 6, true)?;
    live_pair(
        "multi-interval",
        started_at,
        multi_interval_candidate(),
        batches,
    )?
    .assert_shadow_matches_live()
}

#[test]
fn shadow_reports_a_candidate_the_session_could_not_warm() -> Result<(), Box<dyn std::error::Error>>
{
    let started_at = time("2026-10-01T00:00:00.250Z");
    // Four pre-start bars, but the 22:00 slot is missing: the trailing run is too short.
    let batches = late_pre_start_batches(started_at, hourly([-5, -4, -3, -1])?, 4, false)?;
    let pair = live_pair("gap", started_at, breakout_candidate(), batches)?;
    assert!(
        pair.live_decisions()?.is_empty(),
        "the live session must still be waiting"
    );
    let outcome = pair.shadow();
    assert!(
        matches!(
            outcome,
            Err(LabError::InsufficientWarmup(ref message))
                if message.contains("needs 3") && message.contains("warmed 0")
        ),
        "an un-warmed candidate must be reported: {outcome:?}"
    );
    // A shadow request has no `range`; the hint names the candidate it can change.
    let hint = outcome.err().ok_or("missing error")?.actionable_hint();
    assert_eq!(
        hint.offending_field.as_deref(),
        Some("candidate_policy_ref")
    );
    Ok(())
}

#[test]
fn shadow_ignores_a_revision_persisted_after_the_session_would_have_warmed()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    let mut batches = late_pre_start_batches(started_at, hourly(-4..0)?, 5, false)?;
    // After the first decision a provider page revises the last pre-start slot.
    let revised = bar(CandleInterval::H1, hour(-1), 151)?;
    batches.insert(
        2,
        Batch {
            at: after(hour(1), Duration::minutes(30)),
            bars: vec![revised],
        },
    );
    live_pair("revision", started_at, breakout_candidate(), batches)?.assert_shadow_matches_live()
}

#[test]
fn shadow_never_trims_required_warm_up_to_fit_post_start_rows()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    let mut pre_start = hourly(-64..0)?;
    pre_start.extend(quarter_hourly(-6, 0)?);
    let batches = late_pre_start_batches(started_at, pre_start, 12, true)?;
    let pair = live_pair("budget", started_at, multi_interval_candidate(), batches)?;
    let cutoff = pair.baseline.markets[0]
        .last_finalized_candle_at
        .ok_or("baseline never decided")?;
    let request = PaperShadowRequest {
        session_id: pair.baseline.session_id.clone(),
        market: MarketId::parse_upbit("KRW-BTC")?,
        expected_session_sequence: pair.baseline.sequence,
        expected_baseline_policy_ref: pair.baseline_ref.clone(),
        candidate_policy_ref: pair.candidate_ref.clone(),
        cutoff,
    };
    let plan = backcraft_paper::paper::shadow::prepare(pair.store.paper_shadow_context(&request)?)?;
    let decision_bars = load_event_decision_bars(
        &pair.store.connection,
        &plan.context.baseline_events,
        &request.market,
        CandleInterval::H1,
        cutoff,
    )?;
    assert_eq!(decision_bars.len(), 12);
    // The first deciding reconcile read the 01:00 page, persisted 250 ms after its poll began.
    let warmup_available_by = after(hour(1), Duration::milliseconds(1_250));
    // The session's sizing asks for 64 H1 and 64 M15 pre-start rows: 12 + 64 + 64 = 140 fits,
    // but the 48 post-start M15 rows would then leave only 56 of the 64 H1 warm-up rows.
    let outcome = pair
        .store
        .load_shadow_source_bars_within(&plan, &decision_bars, warmup_available_by, 140)
        .map(|bars| {
            bars.iter()
                .map(|(interval, rows)| (*interval, rows.len()))
                .collect::<Vec<_>>()
        });
    assert!(
        matches!(outcome, Err(LabError::ResourceLimit(_))),
        "required warm-up must not be trimmed to make room: {outcome:?}"
    );
    assert!(
        pair.store
            .load_shadow_source_bars_within(&plan, &decision_bars, warmup_available_by, 200)
            .is_ok()
    );
    Ok(())
}

/// Steady polling with an H4 source: each poll fetches the H1 page, then the H4 page, which is
/// published after the decision page of the same poll.
fn coarse_source_polls(post_start_hours: i64) -> Result<Vec<Step>, LabError> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    let mut pre_start = hourly(-16..0)?;
    pre_start.extend(four_hourly(-16, 0)?);
    let mut steps = vec![Step::Poll {
        at: after(started_at, Duration::seconds(1)),
        pages: vec![pre_start],
    }];
    for slot in 0..post_start_hours {
        let mut pages = vec![hourly([slot])?];
        if (slot + 1).rem_euclid(4) == 0 {
            pages.push(four_hourly(slot - 3, slot + 1)?);
        }
        steps.push(Step::Poll {
            at: after(hour(slot + 1), Duration::seconds(1)),
            pages,
        });
    }
    Ok(steps)
}

#[test]
fn shadow_with_a_source_page_stored_after_the_decision_page()
-> Result<(), Box<dyn std::error::Error>> {
    // Each H4 bar is stored after the H1 page of its poll, beyond that step's read bound; the
    // replay still equals the session.
    let started_at = time("2026-10-01T00:00:00.250Z");
    live_pair_steps(
        "coarse-source",
        started_at,
        source_sma_candidate(CandleInterval::H4, 2),
        coarse_source_polls(9)?,
    )?
    .assert_shadow_matches_live()
}

#[test]
fn shadow_step_does_not_see_rows_a_later_reconcile_with_the_same_now_read()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    let mut pre_start = hourly(-6..0)?;
    pre_start.extend(quarter_hourly(-6, 0)?);
    let mut steps = vec![Step::from(Batch {
        at: after(started_at, Duration::seconds(1)),
        bars: pre_start,
    })];
    for slot in 0..2 {
        let mut bars = hourly([slot])?;
        bars.extend(quarter_hourly(slot, slot + 1)?);
        steps.push(Step::from(Batch {
            at: after(hour(slot + 1), Duration::seconds(1)),
            bars,
        }));
    }
    // Feed recovery stores the 02:00 H1 bar (D1) between ticks, without its M15 bars.
    steps.push(Step::Write {
        at: after(hour(3), Duration::milliseconds(500)),
        bars: hourly([2])?,
    });
    // The next tick: the pre-fetch reconcile processes D1 for the baseline; the poll then
    // publishes the M15 page and the 03:00 H1 page (D2), and the post-fetch reconcile, at the
    // same `now`, processes D2 and the candidate's D1.
    steps.push(Step::Poll {
        at: after(hour(4), Duration::seconds(1)),
        pages: vec![quarter_hourly(2, 4)?, hourly([3])?],
    });
    let pair = live_pair_steps("shared-now", started_at, multi_interval_candidate(), steps)?;
    let d1 = hour(3);
    let baseline_events = pair
        .store
        .paper_list_events(&pair.baseline.session_id, None, 100)?
        .items;
    let d1_sequence = baseline_events
        .iter()
        .find(|event| {
            event
                .candle
                .as_ref()
                .is_some_and(|candle| candle.close_time == d1)
        })
        .ok_or("the baseline must process D1")?
        .sequence;
    let m15_page_persisted_at = after(hour(4), Duration::milliseconds(1_250));
    let request = PaperShadowRequest {
        session_id: pair.baseline.session_id.clone(),
        market: MarketId::parse_upbit("KRW-BTC")?,
        expected_session_sequence: pair.baseline.sequence,
        expected_baseline_policy_ref: pair.baseline_ref.clone(),
        candidate_policy_ref: pair.candidate_ref.clone(),
        cutoff: pair.baseline.markets[0]
            .last_finalized_candle_at
            .ok_or("baseline never decided")?,
    };
    let plan = backcraft_paper::paper::shadow::prepare(pair.store.paper_shadow_context(&request)?)?;
    let input = pair.store.paper_shadow_observations(plan)?;
    let d1_bound = *input
        .reconcile_read_bounds
        .get(&d1_sequence)
        .ok_or("D1 has no read bound")?;
    assert!(
        d1_bound < m15_page_persisted_at,
        "the D1 step read at {d1_bound:?}, before the M15 page stored at {m15_page_persisted_at:?}"
    );
    // Neither the live D1 step nor its replay had the 02:00-03:00 M15 bars.
    drop(backcraft_paper::paper::shadow::evaluate(input)?);
    pair.assert_shadow_matches_live()
}

#[test]
fn shadow_matches_one_reconcile_catching_up_across_a_source_boundary()
-> Result<(), Box<dyn std::error::Error>> {
    let started_at = time("2026-10-01T00:00:00.250Z");
    let mut steps = coarse_source_polls(2)?;
    // Polls for 03:00 and 04:00 are missed; one late poll brings both H1 bars, then the H4 bar
    // closing at 04:00, and a single reconcile processes both decision bars.
    steps.push(Step::Poll {
        at: after(hour(4), Duration::minutes(5)),
        pages: vec![hourly([2, 3])?, four_hourly(0, 4)?],
    });
    steps.extend(coarse_source_polls(6)?.into_iter().skip(5));
    let pair = live_pair_steps(
        "catch-up",
        started_at,
        source_sma_candidate(CandleInterval::H4, 2),
        steps,
    )?;
    // The single reconcile read the H4 page, which no saved record shows: the running bound stops
    // at the H1 page, and the replay still equals the session.
    let live = pair.live_decisions()?;
    assert!(live.contains_key(&hour(3)) && live.contains_key(&hour(4)));
    pair.assert_shadow_matches_live()
}
