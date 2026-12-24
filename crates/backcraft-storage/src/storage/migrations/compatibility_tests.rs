//! Database compatibility pins: migration ledger order/checksums, fresh
//! database identity, and fill receipt sequence ordering & immutability.

use super::{MIGRATIONS, apply};
use crate::storage::Store;
use backcraft_contracts::ContentHash;
use rusqlite::Connection;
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
fn fill_receipts_survive_vacuum_late_arrival_and_restart() {
    let root = TempRoot::new("fill-receipts");
    drop(Store::open(&root.0).expect("open fresh store"));
    let path = root.0.join(crate::storage::DATABASE_FILE);
    let connection = Connection::open(&path).expect("open fresh database");
    connection.execute_batch("PRAGMA foreign_keys=ON;").unwrap();
    connection
        .execute_batch(
            "INSERT INTO automation_sessions(\
                 session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                 frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
             ) VALUES ('session-1','request-1','live:upbit','LIVE','STOPPED',1,'{}','{}',\
                       'KRW-BTC','h1','{}','{}','2025-01-01T14:00:00Z','2025-01-01T14:00:00Z');
             INSERT INTO automation_candles(session_id,observation_id,close_time_utc,content_digest,candle_json,checkpoint_json)\
             VALUES ('session-1','observation-1','2025-01-01T14:59:00Z','digest','{}','{}');
             INSERT INTO automation_intents(intent_id,session_id,observation_id,decision_time_utc,action,state,evaluation_json,created_at_utc)\
             VALUES ('intent-1','session-1','observation-1','2025-01-01T14:59:00Z','BUY','ORDER_RECONCILED','{}','2025-01-01T14:59:00Z');
             INSERT INTO automation_orders(\
                 client_identifier,intent_id,session_id,account_identity,order_request_json,rules_snapshot_json,\
                 request_digest,market,side,state,requested_notional_krw,decision_mark_krw,reserve_quote_krw,\
                 reserve_asset,reserved_asset_volume,reserved_fee_krw,remaining_fee_krw,executed_volume,\
                 remaining_volume,paid_fee_krw,locked_amount,locked_currency,trades_count,created_at_utc,updated_at_utc\
             ) VALUES ('order-1','intent-1','session-1','live:upbit','{}','{}','digest',\
                       'KRW-BTC','BID','FILLED','9000','1000','9004.5','BTC','0','4.5','0','9',\
                       '0','4.5','0','KRW',1,'2025-01-01T14:59:00Z','2025-01-01T14:59:00Z');",
        )
        .expect("seed order parent rows");
    let insert = "INSERT INTO automation_fills(\
        trade_uuid,client_identifier,session_id,market,side,price_krw,volume,\
        funds_krw,trade_time_utc,source_digest,created_at_utc) \
        SELECT ?1,client_identifier,session_id,market,side,'10','500','5000',\
        ?2,'original-source',?3 FROM automation_orders";
    let early = "2025-01-01T14:59:58Z";
    let tied = "2025-01-01T14:59:59Z";
    let late = "2025-01-01T15:00:00Z";
    // Row insertion order differs from receipt time, UUID order and trade time.
    for values in [
        ["late", early, late],
        ["z", tied, tied],
        ["a", tied, tied],
        ["b", early, late],
    ] {
        assert_eq!(connection.execute(insert, values).unwrap(), 1);
    }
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
            ("late".into(), 1, false),
            ("b".into(), 4, false),
            ("z".into(), 2, false),
            ("a".into(), 3, false)
        ]
    );
}
