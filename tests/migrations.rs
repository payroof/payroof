//! The schema: one migration, the constraints it enforces and the connection settings.
mod common;
use common::Database;
use sqlx::SqlitePool;

#[test]
fn there_is_a_single_initial_migration() {
    let migrations = sqlx::migrate!("./migrations").migrations;
    assert_eq!(migrations.len(), 1);
    assert_eq!(migrations[0].version, 1);
}

#[tokio::test]
async fn the_schema_enforces_its_constraints() {
    let db = common::pool(None).await;
    for q in [
        "INSERT INTO chain_state(id,chain) VALUES(1,'c')",
        "INSERT INTO projects(id,public_id,project,recovery_public_key,mode,created_at)
         VALUES(1,'prj_1','p',zeroblob(32),'bip32',0)",
        "INSERT INTO addresses(id,project_id,address_index,reference,watch_until)
         VALUES(1,1,0,'r',0)",
        "INSERT INTO create2_terms VALUES(1,1,0,zeroblob(20),zeroblob(32),zeroblob(20),NULL,0)",
        "INSERT INTO access(id,project_id,secret_hash,name,permissions_json,created_at)
         VALUES('acc_1',1,zeroblob(32),'n','[]',0)",
        "INSERT INTO transfers VALUES('tr_1',1,1,1,'a','0xa','0xfrom','0xt',0,'1','confirmed',1,'0xb',0,NULL)",
        "INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at)
         VALUES('wh_1',1,'https://x','[\"seen\"]','x',0)",
    ] {
        sqlx::query(q).execute(&db).await.unwrap();
    }
    // A transfer can be seen, orphaned and seen again: events are not unique per transfer.
    for (id, event) in [("evt_1", "seen"), ("evt_2", "orphaned"), ("evt_3", "seen")] {
        sqlx::query("INSERT INTO transfer_events VALUES(?,'tr_1',?,'{}',0)")
            .bind(id)
            .bind(event)
            .execute(&db)
            .await
            .unwrap();
    }
    for bad in [
        // Foreign keys and checks.
        "INSERT INTO transfer_events VALUES('evt_4','tr_none','seen','{}',0)",
        "INSERT INTO transfer_events VALUES('evt_4','tr_1','other','{}',0)",
        "INSERT INTO projects(public_id,project,recovery_public_key,mode,created_at)
         VALUES('prj_2','q',zeroblob(31),'bip32',0)",
        "INSERT INTO projects(public_id,project,recovery_public_key,mode,created_at)
         VALUES('prj_2','q',randomblob(32),'xpub',0)",
        // One record per reference; a permanent record has no watch time and vice versa.
        "INSERT INTO addresses(project_id,address_index,reference,watch_until) VALUES(1,1,'r',0)",
        "INSERT INTO addresses(project_id,address_index,reference,state,watch_until)
         VALUES(1,1,'s',2,0)",
        "INSERT INTO addresses(project_id,address_index,reference) VALUES(1,1,'s')",
        // A fee has a recipient, and is at most 500 basis points.
        "INSERT INTO create2_terms VALUES(1,1,1,zeroblob(20),zeroblob(32),zeroblob(20),NULL,1)",
        "INSERT INTO create2_terms
         VALUES(1,1,1,zeroblob(20),zeroblob(32),zeroblob(20),zeroblob(20),501)",
        // Terms, records and credentials never change.
        "UPDATE create2_terms SET fee_bps=0",
        "DELETE FROM create2_terms",
        "UPDATE addresses SET address_index=5",
        "UPDATE addresses SET reference='other'",
        "UPDATE projects SET mode='create2'",
        "UPDATE access SET permissions_json='[\"access\"]'",
        // An orphaned transfer says since when.
        "UPDATE transfers SET state='orphaned'",
        "UPDATE server_counters SET unpaid=-1",
        "INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at)
         VALUES('wh_none','evt_1','tr_1','seen',0)",
    ] {
        assert!(sqlx::query(bad).execute(&db).await.is_err(), "{bad}");
    }
    // One delivery per receiver and event.
    let delivery =
        "INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at)
                    VALUES('wh_1','evt_1','tr_1','seen',0)";
    sqlx::query(delivery).execute(&db).await.unwrap();
    assert!(sqlx::query(delivery).execute(&db).await.is_err());
    // Deleting a receiver removes its deliveries.
    sqlx::query("DELETE FROM webhooks WHERE id='wh_1'")
        .execute(&db)
        .await
        .unwrap();
    let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM webhook_deliveries")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
async fn the_database_is_opened_with_the_documented_settings() {
    let path = Database::new();
    let db = payroof::db::connect(&format!("sqlite://{}", path.0.display()))
        .await
        .unwrap();
    async fn pragma(db: &SqlitePool, sql: &'static str) -> i64 {
        sqlx::query_scalar(sql).fetch_one(db).await.unwrap()
    }
    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(mode, "wal");
    assert_eq!(pragma(&db, "PRAGMA foreign_keys").await, 1);
    assert_eq!(pragma(&db, "PRAGMA synchronous").await, 2, "FULL");
    assert_eq!(pragma(&db, "PRAGMA busy_timeout").await, 5000);
    assert_eq!(pragma(&db, "PRAGMA auto_vacuum").await, 2, "INCREMENTAL");
    assert!(
        pragma(&db, "PRAGMA cache_size").await < 0,
        "a size in KiB, not pages"
    );
    db.close().await;
}
