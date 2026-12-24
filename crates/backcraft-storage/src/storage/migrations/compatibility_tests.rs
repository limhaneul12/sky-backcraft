//! Database compatibility pins.
//!
//! They hold the on-disk format still while storage code moves between crates:
//! the migration files and their order, the schema a fresh database gets, the
//! database identity and migration ledger, and a database written by earlier
//! storage code that must open with no migration applied and every row
//! unchanged.
//!
//! The fixture is never regenerated: it stays the "older database" case. A
//! change that adds a migration updates the migration and fresh-schema pins and
//! adds a test that this fixture upgrades through the new migration and reads
//! back; a newer fixture may be added beside it, never in its place.

use super::{MIGRATIONS, apply};
use crate::storage::Store;
use backcraft_contracts::{ContentHash, RequestId};
use rusqlite::Connection;
use rusqlite::types::Value;
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::PathBuf;

/// `(version, name, SHA-256 of the SQL file)` of every migration, in order.
const MIGRATION_PINS: [(i64, &str, &str); 36] = [
    (
        1,
        "0001_initial",
        "962e226d1084730541c848834499a0d992c194905e909194324d396c2fdeb943",
    ),
    (
        2,
        "0002_jobs_runs",
        "e8e714915bf3b1d2bcc4a93e877e5dfe8e39b0bd0a118741b5da0b87ae1a4eba",
    ),
    (
        3,
        "0003_collection_raw_objects",
        "e0be311a31985fd10593cb53402b570d0b349af3af89feb0f921c9948d9a4c60",
    ),
    (
        4,
        "0004_fill_liquidity_source",
        "7efe8ba877315cf748cc505cc38b847784e965e39d3872fc7513967631e2630f",
    ),
    (
        5,
        "0005_dataset_derivations",
        "0668d33a15a7d73c2e4710e416fb3c7192921c2e1228bf6c2dc0ff882e08e73a",
    ),
    (
        6,
        "0006_run_scoped_fact_ids",
        "700a77bdf03a5743b9b6d4c75c443286b0067d6519c47e0a2b0a63b59d2d2ec1",
    ),
    (
        7,
        "0007_policy_registry_history",
        "191ea0738e1ed772a005ea01483214e1f33fb37bd04ad65a3bbba83c45006ed7",
    ),
    (
        8,
        "0008_hard_delete",
        "2d9c49e0e0484d9ef52d8bd9c35d4a1bd042dfa8eac19ebf7783c9f8fa87923d",
    ),
    (
        9,
        "0009_run_ledger_sealing",
        "2d3fcece312ed3c16321f2def3353e608b637b927b42eb1fe1da249fe9f2c51e",
    ),
    (
        10,
        "0010_research_automation",
        "7c06cc819856429255b5fc95a438c3a441c1e4314678176fe1a987f04ba3df67",
    ),
    (
        11,
        "0011_portfolio_research",
        "ab0a743bc93010912408d6fd1caecf84d2c94b03df0c01bca783ae885690c577",
    ),
    (
        12,
        "0012_schedule_recovery",
        "736bc413401fddc61c205d8f74fbba4d05083d0fbd2c9b3a504e213055654108",
    ),
    (
        13,
        "0013_portfolio_projections",
        "26130f6225ee8dd470af6c0382670f5c7ad2ebacb6096fbad556cc5da4d6d2c2",
    ),
    (
        14,
        "0014_trading_control",
        "37324f609e82eeb53f7bec30bd7e27ae6772753e0ee923b766c1e561f0b5d393",
    ),
    (
        15,
        "0015_paper_sessions",
        "91ac153cf5755db25c3984020b031fed13f09808159b7d5ea3620a98d1b8ab37",
    ),
    (
        16,
        "0016_strategy_automation",
        "cb4f3ab6d7a67952b75b5a89f2dc879d987d1f4e461cd028f7d8b9a5822f9eed",
    ),
    (
        17,
        "0017_nullable_market_buy_remaining_volume",
        "fac14816d759f9094b360325a2b9298954d90cdd4077047c911da89afddee5eb",
    ),
    (
        18,
        "0018_account_day_baseline_contract",
        "43f5451c7e1d22c94d290784263dd8212375709a1740484e8f2bf93994f80dcc",
    ),
    (
        19,
        "0019_policy_delete_requests",
        "8cf558da450d5bf6851b861a057de3b68cff1b433d5991a73867f3b7dc964d69",
    ),
    (
        20,
        "0020_live_activation_references",
        "a532a87901b26699dd6d7cb668ac543e28441bc3d523663612a65a44710cff35",
    ),
    (
        21,
        "0021_live_order_control",
        "a6acb05ec92ef8a539651c48f32c22b247a87a65b66338f8cbf1f57068756528",
    ),
    (
        22,
        "0022_private_stream_observations",
        "d7b3bb3cc505491ec9a6be0b2a3365618ae4623f65fc02a56211332174de4a71",
    ),
    (
        23,
        "0023_oauth_public_clients",
        "6233a1475fec2f661a24272704598a3bd637d15565541dd1339d020c05682e7d",
    ),
    (
        24,
        "0024_public_feed_recovery",
        "948a6337621baca3b58a064d2bbdba211fe48368e4d81f7596a1f552af4090cb",
    ),
    (
        25,
        "0025_paper_provider_proofs_index",
        "a0ad3e28f753008f4448a25ec3b71c9c4cc914f8979cc71fbe92936f261788da",
    ),
    (
        26,
        "0026_decision_deferred_automation_events",
        "e475ade2f2448394470a8ecc96746118d569722a5d65ca79417efdad6159e8a2",
    ),
    (
        27,
        "0027_automation_debrief_receipts",
        "16f5f606b8e7ff78ec20fd88a724fbb8c7572c2a1905bd32ad4e275d681ec03c",
    ),
    (
        28,
        "0028_account_flow_acknowledgements",
        "54f0b618f199b6acf1593741e545d4fcecfc8e5db759ff8e01dd66b44031dbc8",
    ),
    (
        29,
        "0029_emergency_clear_and_asset_flows",
        "6dcb1e5224385e259108f407bfd35c981202f317820d6303c0e6f1c480d4767c",
    ),
    (
        30,
        "0030_automation_active_window",
        "8ad884399730f8f66aee5960a6769bdd2b88ea7dc11fee3ce41f4e3559a3fbdf",
    ),
    (
        31,
        "0031_fill_receipt_order",
        "e350755e6c1b86bdcbf3f34f83f0b360f5a6e42259f0fc27b19c14351782b475",
    ),
    (
        32,
        "0032_strategy_adoption_approvals",
        "051e0b3c985750f251abc645f30d561db086caf4fc02a47f680597206621a14a",
    ),
    (
        33,
        "0033_strategy_capital_allocations",
        "2036d5123eda7f40cce217f9b66380e0f103e05cd72d79f80fdf599ed582d4fd",
    ),
    (
        34,
        "0034_hot_read_indexes",
        "47a6e604f2761f11425c9db17bebda19915077c20d8dc67c124ba86e834f16c1",
    ),
    (
        35,
        "0035_automation_tactical_order",
        "224dc2cbef7c1d565d4c55b4775f5de727cb8a6ef014ecfbfdb1dd5edbdce029",
    ),
    (
        36,
        "0036_drop_retired_tables",
        "7bf904565877d1778808d73a21d9a59c8b5914a1452a7687bfbc5d190c953fcc",
    ),
];

/// Migrations the compatibility fixture was written at.
const FIXTURE_MIGRATIONS: usize = 28;

/// Tables dropped by migration 0036; empty in the fixture and absent after upgrade.
const TABLES_DROPPED_AFTER_FIXTURE: [&str; 9] = [
    "dataset_derivations",
    "dataset_observation_constituents",
    "evidence_snapshot_members",
    "evidence_snapshots",
    "evidence_version_markets",
    "evidence_version_sources",
    "evidence_versions",
    "oauth_public_clients",
    "observation_constituents",
];

/// Tables added after the fixture was written; it upgrades to them empty.
const TABLES_ADDED_AFTER_FIXTURE: [&str; 14] = [
    "automation_account_asset_flow_acknowledgements",
    "automation_account_capital_caps",
    "automation_adoption_audit_events",
    "automation_adoption_policies",
    "automation_adoption_requests",
    "automation_capital_requests",
    "automation_position_releases",
    "automation_session_approvals",
    "automation_session_windows",
    "automation_strategy_approvals",
    "automation_strategy_capital_allocations",
    "automation_strategy_capital_events",
    "automation_synthetic_observations",
    "trading_control_emergency_clears",
];

/// Digest of the ordered `sqlite_master` dump of a freshly migrated database.
const FRESH_SCHEMA_DIGEST: &str =
    "28b5a99e8a129cd13c3b699d47f05f7a2edaf26f94e0c8fb759bc250d41b666d";

/// Digest of every row of every table in the compatibility fixture.
const FIXTURE_ROWS_DIGEST: &str =
    "cce38a1f54ff4c4a5828978fdff6eab242217af072ecf5af97b6634f21de901c";

/// Created, migrated and populated by the storage code before the move; see
/// `generate_storage_compatibility_fixture` in the account-flow tests.
///
/// What the fixture holds:
/// - written by store calls: the trading control, account reads, an
///   account-flow acknowledgement and the resume after it, one decided and
///   admitted order with its intent and risk reservation, and the live-order
///   control;
/// - the LIVE automation session row itself: inserted by raw SQL with a real
///   frozen policy and risk policy, its feed cursors then set by raw SQL;
/// - written by raw SQL with placeholder `'{}'` JSON that no test decodes: a
///   policy and its revision, a paper session and its market checkpoint, a
///   plan, a job and its attempt, a run and its run models;
/// - no rows at all: automation fills, fee accruals, private-stream
///   observations, account day baselines, debrief receipts, paper events,
///   run orders and fills, the run ledger and live-order fail-safe closures.
///
/// The journey fixture in the runtime's job tests covers those with real
/// writes and decodes every row through the production readers.
const FIXTURE: &[u8] = include_bytes!("compatibility-fixture.sqlite.gz");

struct TempRoot(PathBuf);

impl TempRoot {
    fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!(
            "sky-backcraft-storage-compat-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system clock")
                .as_nanos()
        ));
        std::fs::create_dir_all(&path).expect("create compatibility root");
        Self(path)
    }
}

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn render(value: Value) -> String {
    match value {
        Value::Null => "N".into(),
        Value::Integer(integer) => format!("I{integer}"),
        Value::Real(real) => format!("R{real:?}"),
        Value::Text(text) => format!("T{text:?}"),
        Value::Blob(blob) => format!("B{}", ContentHash::of_bytes(&blob)),
    }
}

/// Every row of every table, rows sorted within each table, as one digest.
fn rows_digest(connection: &Connection) -> String {
    rows_digest_except(connection, &[])
}

/// As [`rows_digest`], leaving out the `excluded` tables.
fn rows_digest_except(connection: &Connection, excluded: &[&str]) -> String {
    let mut tables = connection
        .prepare(
            "SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' \
             ORDER BY name",
        )
        .expect("list tables");
    let tables = tables
        .query_map([], |row| row.get::<_, String>(0))
        .expect("query tables")
        .collect::<Result<Vec<_>, _>>()
        .expect("read tables");
    let mut dump = String::new();
    for table in tables {
        if excluded.contains(&table.as_str()) {
            continue;
        }
        let mut statement = connection
            .prepare(&format!("SELECT * FROM \"{table}\""))
            .expect("select table rows");
        let columns = statement.column_count();
        let mut rows = statement
            .query_map([], |row| {
                (0..columns)
                    .map(|index| row.get::<_, Value>(index).map(render))
                    .collect::<Result<Vec<_>, _>>()
                    .map(|cells| cells.join("\u{1f}"))
            })
            .expect("query table rows")
            .collect::<Result<Vec<_>, _>>()
            .expect("read table rows");
        rows.sort();
        writeln!(dump, "{table} {}", rows.len()).expect("write dump");
        for row in rows {
            writeln!(dump, "{row}").expect("write dump");
        }
    }
    ContentHash::of_bytes(dump.as_bytes()).to_string()
}

fn ledger(connection: &Connection) -> Vec<(i64, String, String)> {
    connection
        .prepare("SELECT version,name,checksum FROM schema_migrations ORDER BY version")
        .expect("prepare ledger")
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))
        .expect("query ledger")
        .collect::<Result<Vec<_>, _>>()
        .expect("read ledger")
}

fn pinned_ledger() -> Vec<(i64, String, String)> {
    MIGRATION_PINS
        .iter()
        .map(|&(version, name, checksum)| (version, name.to_owned(), checksum.to_owned()))
        .collect()
}

#[test]
fn migration_files_are_pinned_in_order() {
    assert_eq!(MIGRATIONS.len(), MIGRATION_PINS.len());
    for (&(version, name, sql), &(pinned_version, pinned_name, checksum)) in
        MIGRATIONS.iter().zip(MIGRATION_PINS.iter())
    {
        assert_eq!((version, name), (pinned_version, pinned_name));
        assert_eq!(
            ContentHash::of_bytes(sql.as_bytes()).to_string(),
            checksum,
            "migration {name} changed"
        );
    }
}

#[test]
fn a_freshly_migrated_schema_is_pinned() {
    let mut connection = Connection::open_in_memory().expect("open in-memory database");
    apply(&mut connection).expect("migrate");
    let mut statement = connection
        .prepare("SELECT type,name,tbl_name,sql FROM sqlite_master ORDER BY type,name")
        .expect("prepare schema dump");
    let dump = statement
        .query_map([], |row| {
            Ok(format!(
                "{}\u{1f}{}\u{1f}{}\u{1f}{}",
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<String>>(3)?.unwrap_or_default()
            ))
        })
        .expect("query schema")
        .collect::<Result<Vec<_>, _>>()
        .expect("read schema")
        .join("\n");
    assert_eq!(
        ContentHash::of_bytes(dump.as_bytes()).to_string(),
        FRESH_SCHEMA_DIGEST
    );
}

#[test]
fn database_identity_and_migration_ledger_are_pinned() {
    let root = TempRoot::new("identity");
    drop(Store::open(&root.0).expect("open fresh store"));
    let connection = Connection::open(root.0.join(crate::storage::DATABASE_FILE)).expect("reopen");
    let pragma = |name: &str| -> i64 {
        connection
            .pragma_query_value(None, name, |row| row.get(0))
            .expect("read pragma")
    };
    assert_eq!(pragma("application_id"), 0);
    assert_eq!(pragma("user_version"), 0);
    assert_eq!(ledger(&connection), pinned_ledger());
}

#[test]
fn fill_receipts_survive_upgrade_vacuum_late_arrival_and_restart() {
    let root = TempRoot::new("fill-receipts");
    let path = root.0.join(crate::storage::DATABASE_FILE);
    let mut db = Vec::new();
    flate2::read::GzDecoder::new(FIXTURE)
        .read_to_end(&mut db)
        .expect("read historical database");
    std::fs::write(&path, db).expect("copy immutable fixture");
    let mut connection = Connection::open(&path).expect("open isolated historical database");
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    let insert = "INSERT INTO automation_fills(\
        trade_uuid,client_identifier,session_id,market,side,price_krw,volume,\
        funds_krw,trade_time_utc,source_digest,created_at_utc) \
        SELECT ?1,client_identifier,session_id,market,side,'10','500','5000',\
        ?2,'original-source',?3 FROM automation_orders";
    let early = "2025-01-01T14:59:58Z";
    let tied = "2025-01-01T14:59:59Z";
    let late = "2025-01-01T15:00:00Z";
    // Row insertion order differs from receipt time, UUID order and trade time.
    for values in [["late", early, late], ["z", tied, tied], ["a", tied, tied]] {
        assert_eq!(connection.execute(insert, values).unwrap(), 1);
    }
    apply(&mut connection).expect("upgrade with tied receipts");
    assert_eq!(connection.execute(insert, ["b", early, late]).unwrap(), 1);
    assert!(connection.execute(insert, ["z", tied, late]).is_err());
    assert!(
        connection
            .execute(
                "UPDATE automation_fills SET receipt_sequence=50 WHERE trade_uuid='a'",
                []
            )
            .is_err()
    );
    connection.execute_batch("VACUUM;").unwrap();
    drop(connection);
    let mut reopened = Connection::open(path).unwrap();
    apply(&mut reopened).expect("restart must preserve receipt order");
    let mut read = reopened
        .prepare(
            "SELECT trade_uuid,receipt_sequence,receipt_order_inferred,source_digest \
         FROM automation_fills ORDER BY trade_time_utc,receipt_sequence",
        )
        .unwrap();
    let rows = read
        .query_map([], |row| {
            assert_eq!(row.get::<_, String>(3)?, "original-source");
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, bool>(2)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        rows,
        [
            ("late".into(), 3, false),
            ("b".into(), 4, false),
            ("z".into(), 1, true),
            ("a".into(), 2, true)
        ]
    );
}

fn read_surviving_plans(
    conn: &Connection,
) -> Vec<(String, String, String, String, String, String)> {
    conn.prepare(
        "SELECT id, request_id, config_digest, input_digest, original_request_json, \
         resolved_plan_json FROM plans ORDER BY id",
    )
    .expect("prepare plans query")
    .query_map([], |row| {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
            row.get(5)?,
        ))
    })
    .expect("query plans")
    .collect::<Result<Vec<_>, _>>()
    .expect("read plans")
}

#[test]
fn a_database_written_before_the_move_upgrades_through_later_migrations_with_unchanged_rows() {
    let root = TempRoot::new("fixture");
    let mut database = Vec::new();
    flate2::read::GzDecoder::new(FIXTURE)
        .read_to_end(&mut database)
        .expect("decompress fixture");
    let path = root.0.join(crate::storage::DATABASE_FILE);
    std::fs::write(&path, database).expect("write fixture database");

    let before = Connection::open(&path).expect("open fixture");
    assert_eq!(ledger(&before), pinned_ledger()[..FIXTURE_MIGRATIONS]);
    assert_eq!(rows_digest(&before), FIXTURE_ROWS_DIGEST);
    for table in TABLES_DROPPED_AFTER_FIXTURE {
        let rows: i64 = before
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count retired table before upgrade");
        assert_eq!(rows, 0, "retired table {table} must be empty in fixture");
    }
    let plans_before = read_surviving_plans(&before);
    let mut excluded_before = vec!["schema_migrations", "plans"];
    excluded_before.extend(TABLES_DROPPED_AFTER_FIXTURE);
    let rows_before = rows_digest_except(&before, &excluded_before);
    drop(before);

    let store = Store::open(&root.0).expect("open fixture with the current storage code");
    let control = store
        .trading_control_snapshot()
        .expect("read trading control");
    assert_eq!(
        control.state,
        backcraft_upbit::upbit::control::TradingControlState::Running
    );
    assert_eq!(control.sequence, 1);
    let live = store
        .live_order_control_snapshot()
        .expect("read live-order control");
    assert_eq!(
        (
            live.boot_epoch.as_str(),
            live.sequence,
            live.live_trading_enabled,
            live.available
        ),
        ("compat-boot", 1, true, true)
    );
    for request in ["compat-acknowledgement", "compat-resume"] {
        let readback = store
            .automation_readback_request(&RequestId::new(request).expect("request id"))
            .expect("read request");
        assert_eq!(
            readback.state,
            backcraft_contracts::AutomationRequestReadbackState::Applied
        );
    }
    drop(store);

    let after = Connection::open(&path).expect("reopen fixture");
    assert_eq!(ledger(&after), pinned_ledger());
    for table in TABLES_DROPPED_AFTER_FIXTURE {
        let exists: i64 = after
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [table],
                |row| row.get(0),
            )
            .expect("check dropped table");
        assert_eq!(exists, 0, "retired table {table} should be dropped by v36");
    }
    let plan_columns: Vec<String> = after
        .prepare("PRAGMA table_info(plans)")
        .expect("prepare plans table_info")
        .query_map([], |row| row.get::<_, String>(1))
        .expect("query plans table_info")
        .collect::<Result<Vec<_>, _>>()
        .expect("read plans table_info");
    assert_eq!(
        plan_columns,
        vec![
            "id",
            "request_id",
            "config_digest",
            "input_digest",
            "original_request_json",
            "resolved_plan_json"
        ]
    );
    assert_eq!(read_surviving_plans(&after), plans_before);
    let mut upgraded = vec!["schema_migrations", "plans"];
    upgraded.extend(TABLES_ADDED_AFTER_FIXTURE);
    assert_eq!(rows_digest_except(&after, &upgraded), rows_before);
    for table in TABLES_ADDED_AFTER_FIXTURE {
        let rows: i64 = after
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .expect("count added table");
        assert_eq!(rows, 0, "{table}");
    }
}
