use super::harness::{TestEnvironment, ts};
use backcraft_cli::contracts::MarketId;
use rust_decimal::Decimal;

#[test]
fn t1_06_storage_reports_table_and_index_byte_counts() -> Result<(), Box<dyn std::error::Error>> {
    let env = TestEnvironment::new("storage-stats")?;
    let store = backcraft_storage::storage::Store::open(&env.root)?;
    let diag = store.database_health_diagnostics()?;

    assert_eq!(diag.page_size, 4096);
    assert!(diag.total_pages > 0);
    assert!(!diag.tables.is_empty(), "expected tables in SQLite catalog");

    let table_names: Vec<&str> = diag.tables.iter().map(|t| t.name.as_str()).collect();
    assert!(
        table_names.contains(&"runs"),
        "catalog must include runs table"
    );
    assert!(
        table_names.contains(&"plans"),
        "catalog must include plans table"
    );

    let total_indexes: usize = diag.tables.iter().map(|t| t.indexes.len()).sum();
    assert!(
        total_indexes > 0,
        "expected secondary indexes in SQLite schema"
    );
    Ok(())
}

#[test]
fn t1_06_storage_wal_uncheckpointed_frame_lag_reported() -> Result<(), Box<dyn std::error::Error>> {
    let env = TestEnvironment::new("storage-wal-lag")?;
    let store = backcraft_storage::storage::Store::open(&env.root)?;
    let diag = store.database_health_diagnostics()?;

    let wal = &diag.wal_health;
    assert_eq!(wal.page_size, 4096);
    assert_eq!(
        wal.uncheckpointed_frame_lag,
        wal.total_frames.saturating_sub(wal.checkpointed_frames)
    );
    assert!(!wal.busy);
    Ok(())
}

#[test]
fn t1_06_storage_compact_measures_reclaimed_bytes() -> Result<(), Box<dyn std::error::Error>> {
    let env = TestEnvironment::new("storage-compact")?;
    let mut store = backcraft_storage::storage::Store::open(&env.root)?;
    let outcome = store.compact_database()?;
    assert_eq!(outcome.integrity, "ok");
    assert_eq!(
        outcome.reclaimed_bytes,
        outcome
            .before
            .effective_db_bytes
            .saturating_sub(outcome.after.effective_db_bytes)
    );
    Ok(())
}

#[test]
fn t1_09_preflight_projects_execution_and_decision_events() -> Result<(), Box<dyn std::error::Error>>
{
    use backcraft_cli::contracts::{CandleInterval, UtcRange};
    let mut spec = super::harness::replay_spec(UtcRange::new(ts(0)?, ts(3600)?)?)?;
    spec.decision_interval = CandleInterval::M5;
    let result = backcraft_research::planning::preflight_experiment_spec(&spec)?;
    assert_eq!(result.request_size.model_count, Some(1));
    assert_eq!(result.request_size.run_events, Some(12 * 12 + 60));
    assert!(result.within_limits);
    assert!(result.exceeded_limits.is_empty());
    Ok(())
}

#[test]
fn t1_09_preflight_reports_only_the_exceeded_run_cap() -> Result<(), Box<dyn std::error::Error>> {
    use backcraft_cli::contracts::{LimitItem, StrategySpec, UtcRange};
    let mut spec = super::harness::replay_spec(UtcRange::new(ts(0)?, ts(6000 * 60)?)?)?;
    spec.markets.push(MarketId::parse_upbit("KRW-ETH")?);
    spec.markets.push(MarketId::parse_upbit("KRW-XRP")?);
    spec.strategies.push(StrategySpec::S2 {
        entry_length: 20,
        exit_length: 10,
    });
    let result = backcraft_research::planning::preflight_experiment_spec(&spec)?;
    assert!(!result.within_limits);
    assert_eq!(result.request_size.max_model_events, Some(78_000));
    assert_eq!(result.request_size.run_events, Some(468_000));
    let [limit] = result.exceeded_limits.as_slice() else {
        panic!("expected exactly the run limit");
    };
    assert_eq!(limit.item, LimitItem::RunEvents);
    assert_eq!(limit.excess, 68_000);
    assert!(!limit.reduction_conditions.is_empty());
    Ok(())
}

#[test]
fn t1_12_checkpoint_captures_pending_order_and_then_position()
-> Result<(), Box<dyn std::error::Error>> {
    let (plan, dataset, run_id) = super::harness::segmented_replay_fixture()?;
    let admission = &plan.admissions[0];
    let start = plan.spec.range.start().0.timestamp();
    let split = |offset| {
        backcraft_engine::engine::run_model_split_continuous(
            &plan,
            std::slice::from_ref(&dataset),
            None,
            &run_id,
            admission,
            0,
            ts(start + offset)?,
            &|| false,
        )
    };
    let (before_fill, ledger) = split(60)?;
    let pending = before_fill
        .pending_order
        .expect("buy awaits the next execution open");
    assert_eq!(pending.order_id, ledger.fills[0].order_id);
    assert_eq!(before_fill.account.qty.get(), Decimal::ZERO);
    assert_eq!(before_fill.account.cash_total, plan.spec.initial_cash);
    assert!(before_fill.account.cash_reserved.get() > Decimal::ZERO);

    let (after_fill, _) = split(180)?;
    assert!(after_fill.account.qty.get() > Decimal::ZERO);
    assert!(after_fill.account.price_basis.get() > Decimal::ZERO);
    assert!(after_fill.last_sequence > before_fill.last_sequence);
    Ok(())
}
