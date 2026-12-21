//! The schema: one migration, the constraints it enforces and the connection settings.
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqlitePoolOptions},
};

async fn memory() -> SqlitePool {
    let options: SqliteConnectOptions = "sqlite::memory:".parse().unwrap();
    let db = SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options.foreign_keys(true))
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    db
}

#[test]
fn there_is_a_single_initial_migration() {
    let migrations = sqlx::migrate!("./migrations").migrations;
    assert_eq!(migrations.len(), 1);
    assert_eq!(migrations[0].version, 1);
}

#[tokio::test]
async fn the_schema_enforces_its_constraints() {
    let db = memory().await;
    for q in [
        "INSERT INTO projects(id,project,recovery_public_key,created_at) VALUES(1,'p',zeroblob(32),0)",
        "INSERT INTO receive_mappings(id,project_id,reference,address_index,address,created_at) VALUES(1,1,'r',0,'0xa',0)",
        "INSERT INTO transfers VALUES('tr_1',1,1,'c','a','0xa','0xfrom','0xt',0,'1','confirmed',1,'0xb')",
        "INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at) VALUES('wh_1',1,'https://x','[\"seen\"]','x',0)",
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
        "INSERT INTO transfer_events VALUES('evt_4','tr_none','seen','{}',0)", // foreign key
        "INSERT INTO transfer_events VALUES('evt_4','tr_1','other','{}',0)",   // event CHECK
        "INSERT INTO receive_mappings(project_id,reference,address_index,address,created_at) VALUES(1,'r',1,'0xb',0)", // unique reference
        "INSERT INTO receive_mappings(project_id,reference,address_index,address,created_at) VALUES(1,'s',0,'0xb',0)", // unique index
        "INSERT INTO projects(project,recovery_public_key,created_at) VALUES('q',zeroblob(31),0)", // key length
        "INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at) VALUES('wh_none','evt_1','tr_1','seen',0)", // foreign key
    ] {
        assert!(sqlx::query(bad).execute(&db).await.is_err(), "{bad}");
    }
    // One delivery per receiver and event.
    let delivery = "INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at) VALUES('wh_1','evt_1','tr_1','seen',0)";
    sqlx::query(delivery).execute(&db).await.unwrap();
    assert!(sqlx::query(delivery).execute(&db).await.is_err());
    // A reference's address never changes; confirmation order is assigned once per position.
    assert!(
        sqlx::query("UPDATE receive_mappings SET address='0xc' WHERE id=1")
            .execute(&db)
            .await
            .is_err()
    );
    sqlx::query("INSERT INTO receive_mappings(id,project_id,reference,address_index,address,confirmed_sequence,created_at) VALUES(2,1,'t',1,'0xd',1,0)")
        .execute(&db)
        .await
        .unwrap();
    assert!(
        sqlx::query("UPDATE receive_mappings SET confirmed_sequence=1 WHERE id=1")
            .execute(&db)
            .await
            .is_err(),
        "confirmed_sequence is unique per project"
    );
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
    let path = std::env::temp_dir().join(format!(
        "payroof-db-{}.sqlite",
        payroof::security::secret::id("test_").unwrap()
    ));
    let db = payroof::db::connect(&format!("sqlite://{}", path.display()))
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
    assert_eq!(pragma(&db, "PRAGMA synchronous").await, 1, "NORMAL");
    assert_eq!(pragma(&db, "PRAGMA busy_timeout").await, 5000);
    assert_eq!(pragma(&db, "PRAGMA auto_vacuum").await, 2, "INCREMENTAL");
    assert!(
        pragma(&db, "PRAGMA cache_size").await < 0,
        "a size in KiB, not pages"
    );
    db.close().await;
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
}
