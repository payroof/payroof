//! Migrations applied to a database that already holds data from an earlier schema.
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use std::borrow::Cow;

/// 0003 rebuilds `transfer_events`, which `webhook_deliveries` references, with foreign keys on.
/// Existing events and deliveries must survive, and the new schema must allow what the old refused.
#[tokio::test]
async fn rebuilding_transfer_events_keeps_rows_and_their_deliveries() {
    let options: SqliteConnectOptions = "sqlite::memory:".parse().unwrap();
    let db = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options.foreign_keys(true))
        .await
        .unwrap();
    let all = sqlx::migrate!("./migrations");
    let mut old = sqlx::migrate!("./migrations");
    old.migrations = Cow::Owned(
        all.migrations
            .iter()
            .filter(|m| m.version < 3)
            .cloned()
            .collect(),
    );
    old.run(&db).await.unwrap();
    for q in [
        "INSERT INTO projects(id,project,recovery_public_key,created_at) VALUES(1,'p',zeroblob(32),0)",
        "INSERT INTO receive_mappings(id,project_id,reference,address_index,address,allocated_sequence,created_at) VALUES(1,1,'r',0,'0xa',1,0)",
        "INSERT INTO transfers VALUES('tr_1',1,1,'c','a','0xa','0xt',0,'1','confirmed',1,'0xb')",
        "INSERT INTO transfer_events VALUES('evt_1','tr_1','seen','{}',0)",
        "INSERT INTO transfer_events VALUES('evt_2','tr_1','confirmed','{}',0)",
        "INSERT INTO webhooks VALUES('wh_1',1,'https://x','[\"seen\"]','x',0)",
        "INSERT INTO webhook_deliveries(webhook_id,event_id,next_attempt_at,sent_at) VALUES('wh_1','evt_1',0,5)",
    ] {
        sqlx::query(q).execute(&db).await.unwrap();
    }
    all.run(&db).await.unwrap();
    let events: Vec<String> = sqlx::query_scalar("SELECT id FROM transfer_events ORDER BY rowid")
        .fetch_all(&db)
        .await
        .unwrap();
    assert_eq!(events, ["evt_1", "evt_2"]);
    let sent: i64 =
        sqlx::query_scalar("SELECT sent_at FROM webhook_deliveries WHERE event_id='evt_1'")
            .fetch_one(&db)
            .await
            .unwrap();
    assert_eq!(sent, 5);
    // Foreign keys are enforced again, and the rebuilt table has the new rules.
    let on: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(on, 1);
    for (id, event) in [("evt_3", "seen"), ("evt_4", "orphaned")] {
        sqlx::query("INSERT INTO transfer_events VALUES(?,'tr_1',?,'{}',0)")
            .bind(id)
            .bind(event)
            .execute(&db)
            .await
            .unwrap();
    }
    let orphan = sqlx::query("INSERT INTO transfer_events VALUES('evt_5','tr_none','seen','{}',0)")
        .execute(&db)
        .await;
    assert!(orphan.is_err(), "foreign key to transfers is enforced");
    let bad = sqlx::query("INSERT INTO transfer_events VALUES('evt_6','tr_1','other','{}',0)")
        .execute(&db)
        .await;
    assert!(bad.is_err(), "event CHECK is enforced");
}
