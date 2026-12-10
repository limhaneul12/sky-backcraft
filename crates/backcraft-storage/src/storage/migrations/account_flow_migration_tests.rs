use super::MIGRATIONS;
use crate::storage::Store;
use backcraft_contracts::ContentHash;
use rusqlite::{Connection, params};
use std::path::PathBuf;

struct TempRoot(PathBuf);

impl Drop for TempRoot {
    fn drop(&mut self) {
        let _ignored = std::fs::remove_dir_all(&self.0);
    }
}

type RequestRow = (
    String,
    Option<String>,
    Option<String>,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
);

fn request_rows(connection: &Connection) -> Vec<RequestRow> {
    let mut statement = connection
        .prepare(
            "SELECT request_id,session_id,account_identity,action,payload_digest,request_json,\
                    state,response_json,reason,created_at_utc \
             FROM automation_session_requests ORDER BY request_id",
        )
        .expect("prepare request readback");
    statement
        .query_map([], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
            ))
        })
        .expect("read requests")
        .collect::<Result<_, _>>()
        .expect("collect requests")
}

fn schema_27(path: &std::path::Path) -> Connection {
    let mut connection = Connection::open(path).expect("open schema 27 fixture");
    connection
        .execute_batch(
            "PRAGMA foreign_keys=ON;
             CREATE TABLE schema_migrations (
                 version INTEGER PRIMARY KEY,
                 name TEXT NOT NULL UNIQUE,
                 checksum TEXT NOT NULL,
                 applied_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
             ) STRICT;",
        )
        .expect("create migration ledger");
    for &(version, name, sql) in MIGRATIONS.iter().take(27) {
        let checksum = ContentHash::of_bytes(sql.as_bytes()).to_string();
        let transaction = connection
            .transaction()
            .expect("begin historical migration");
        transaction
            .execute_batch(sql)
            .expect("apply historical migration");
        transaction
            .execute(
                "INSERT INTO schema_migrations(version,name,checksum) VALUES (?1,?2,?3)",
                params![version, name, checksum],
            )
            .expect("record historical migration");
        transaction.commit().expect("commit historical migration");
    }
    connection
}

#[test]
fn account_flow_migration_preserves_every_schema_27_request_row() {
    let root = TempRoot(std::env::temp_dir().join(format!(
        "sky-backcraft-account-flow-migration-{}",
        std::process::id()
    )));
    std::fs::create_dir(&root.0).expect("create migration fixture root");
    let connection = schema_27(&root.0.join("lab.sqlite"));
    connection
        .execute(
            "INSERT INTO automation_sessions(\
                 session_id,start_request_id,account_identity,mode,state,sequence,policy_ref_json,\
                 frozen_policy_json,market,decision_interval,risk_json,checkpoint_json,created_at_utc,updated_at_utc\
             ) VALUES ('session-old','start-old','mock:upbit-default','MOCK','STOPPED',3,'{}','{}',\
                       'KRW-BTC','h1','{}','{}','2026-10-23T00:00:00Z','2026-10-23T00:00:00Z')",
            [],
        )
        .expect("insert prior automation session");
    let rows = [
        (
            "start-old",
            "START",
            "APPLIED",
            Some(r#"{"receipt":{"outcome":"APPLIED"}}"#),
            None,
        ),
        (
            "pause-old",
            "PAUSE",
            "REJECTED",
            None,
            Some("sequence conflict"),
        ),
        ("stop-old", "STOP", "PENDING", None, None),
        (
            "cancel-old",
            "CANCEL_ORDER",
            "APPLIED",
            Some(r#"{"n":1.50}"#),
            None,
        ),
        (
            "baseline-old",
            "RECORD_BASELINE",
            "REJECTED",
            None,
            Some("blocked"),
        ),
    ];
    for (index, (request_id, action, state, response, reason)) in rows.iter().enumerate() {
        connection
            .execute(
                "INSERT INTO automation_session_requests(\
                     request_id,session_id,account_identity,action,payload_digest,request_json,\
                     state,response_json,reason,created_at_utc\
                 ) VALUES (?1,'session-old','mock:upbit-default',?2,?3,?4,?5,?6,?7,?8)",
                params![
                    request_id,
                    action,
                    format!("digest-{index}"),
                    format!(r#"{{"action":"{action}","k":"v {index}"}}"#),
                    state,
                    response,
                    reason,
                    format!("2026-10-23T00:00:0{index}Z"),
                ],
            )
            .expect("insert historical request");
    }
    let before = request_rows(&connection);
    assert_eq!(before.len(), rows.len());
    drop(connection);

    let upgraded = Store::open(&root.0).expect("upgrade schema 27 database");
    let version: i64 = upgraded
        .connection
        .query_row("SELECT MAX(version) FROM schema_migrations", [], |row| {
            row.get(0)
        })
        .expect("read schema version");
    assert_eq!(version, 29);
    assert_eq!(request_rows(&upgraded.connection), before);
    drop(upgraded);
    let reopened = Store::open(&root.0).expect("reopen migrated database");
    assert_eq!(request_rows(&reopened.connection), before);
}
