//! Retention: expired and old rows are deleted in bounded batches, current ones are kept.
use payroof::{App, State, config::Config, maintenance};
use std::sync::Arc;
use zeroize::Zeroizing;

async fn app() -> App {
    let db = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    sqlx::query("PRAGMA foreign_keys=ON")
        .execute(&db)
        .await
        .unwrap();
    let config: Config = toml::from_str(include_str!("../config/payroof.local.toml")).unwrap();
    Arc::new(State {
        db,
        config,
        cursor_key: Zeroizing::new([1; 32]),
        master: Zeroizing::new([2; 32]),
        altcha_key: Zeroizing::new("3".repeat(64)),
        draining: Default::default(),
    })
}

async fn run(app: &App, sql: &'static str) {
    sqlx::query(sql).execute(&app.db).await.unwrap();
}

async fn count(app: &App, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&app.db).await.unwrap()
}

/// Rows past their expiry are deleted however many there are (more than one batch), rows that
/// are current or only just expired stay.
#[tokio::test]
async fn expired_rows_are_deleted_in_batches_and_current_ones_stay() {
    let app = app().await;
    let now = payroof::time::now();
    run(&app, "INSERT INTO projects(id,project,recovery_public_key,created_at) VALUES(1,'p',zeroblob(32),0)").await;
    // 2,500 rate-limit counters expired long ago, one that is current, one expired a moment ago
    // (inside the clock-skew grace).
    sqlx::query("WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<2499) INSERT INTO rate_limits(identity,bucket,window,count,expires_at) SELECT randomblob(32),'b',i,1,1 FROM n")
        .execute(&app.db).await.unwrap();
    for expires in [now + 60, now - 10] {
        sqlx::query("INSERT INTO rate_limits(identity,bucket,window,count,expires_at) VALUES(randomblob(32),'b',0,1,?)")
            .bind(expires).execute(&app.db).await.unwrap();
        sqlx::query("INSERT INTO altcha_replay(fingerprint,purpose,expires_at) VALUES(randomblob(32),'project',?)")
            .bind(expires).execute(&app.db).await.unwrap();
    }
    // A pairing expired two days ago, one that expired an hour ago (kept a day, so late clients
    // are told it is gone), and a live one; same for recovery challenges.
    for expires in [now - 2 * 86_400, now - 3_600, now + 300] {
        sqlx::query("INSERT INTO pairings(id_hash,poll_hash,name,permissions_json,status,expires_at) VALUES(randomblob(32),randomblob(32),'n','[]','pending',?)")
            .bind(expires).execute(&app.db).await.unwrap();
        sqlx::query("INSERT INTO recovery_challenges(id_hash,project_id,challenge,expires_at) VALUES(randomblob(32),1,'c',?)")
            .bind(expires).execute(&app.db).await.unwrap();
    }
    let pruned = maintenance::prune(&app).await.unwrap();
    assert_eq!(
        pruned.expired,
        2_500 + 1 + 1,
        "counters, one pairing, one challenge"
    );
    assert_eq!(count(&app, "SELECT COUNT(*) FROM rate_limits").await, 2);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM altcha_replay").await, 2);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM pairings").await, 2);
    assert_eq!(
        count(&app, "SELECT COUNT(*) FROM recovery_challenges").await,
        2
    );
    // Nothing more to do on the next run.
    assert_eq!(maintenance::prune(&app).await.unwrap(), Default::default());
}

#[tokio::test]
async fn old_deliveries_events_and_revoked_access_age_out() {
    let app = app().await;
    let now = payroof::time::now();
    let old = now - 15 * 86_400; // delivery retention is 14 days
    let recent = now - 86_400;
    run(&app, "INSERT INTO projects(id,project,recovery_public_key,created_at) VALUES(1,'p',zeroblob(32),0)").await;
    run(&app, "INSERT INTO receive_mappings(id,project_id,reference,address_index,address,created_at) VALUES(1,1,'r',0,'0xa',0)").await;
    run(&app, "INSERT INTO transfers VALUES('tr_1',1,1,'c','a','0xa','0xf','0xt',0,'1','confirmed',1,'0xb')").await;
    run(&app, "INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at) VALUES('wh',1,'https://x','[]','x',0)").await;
    // (event, created, sent, failed): every combination of old/recent and pending/sent/failed.
    let rows = [
        ("old_sent", old, Some(old), None),
        ("old_failed", old, None, Some(old)),
        ("old_pending", old, None, None),
        ("recent_sent", recent, Some(recent), None),
        ("recent_pending", recent, None, None),
    ];
    for (event, created, sent, failed) in rows {
        sqlx::query("INSERT INTO transfer_events(id,transfer_id,event,payload_json,created_at) VALUES(?,'tr_1','seen','{}',?)")
            .bind(event).bind(created).execute(&app.db).await.unwrap();
        sqlx::query("INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at,sent_at,failed_at) VALUES('wh',?,'tr_1','seen',?,?,?)")
            .bind(event).bind(created).bind(sent).bind(failed).execute(&app.db).await.unwrap();
    }
    // An old event nothing refers to.
    run(&app, "INSERT INTO transfer_events(id,transfer_id,event,payload_json,created_at) VALUES('orphan_event','tr_1','seen','{}',1)").await;
    // Revoked access: long ago, recently, and a live one.
    for (id, revoked) in [
        ("acc_old", Some(now - 31 * 86_400)),
        ("acc_recent", Some(now - 86_400)),
        ("acc_live", None),
    ] {
        sqlx::query("INSERT INTO access(id,project_id,secret_hash,name,permissions_json,created_at,revoked_at) VALUES(?,1,randomblob(32),'n','[]',0,?)")
            .bind(id).bind(revoked).execute(&app.db).await.unwrap();
    }

    let first = maintenance::prune(&app).await.unwrap();
    assert_eq!(
        (
            first.deliveries,
            first.abandoned,
            first.events,
            first.access
        ),
        (2, 1, 3, 1)
    );
    let left: Vec<String> =
        sqlx::query_scalar("SELECT event_id FROM webhook_deliveries ORDER BY id")
            .fetch_all(&app.db)
            .await
            .unwrap();
    // The old pending delivery was given up, not deleted yet; it no longer blocks its receiver.
    assert_eq!(left, ["old_pending", "recent_sent", "recent_pending"]);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM webhook_deliveries WHERE event_id='old_pending' AND failed_at IS NOT NULL").await, 1);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM webhook_deliveries WHERE event_id='recent_pending' AND failed_at IS NULL").await, 1);
    // Events that deliveries still refer to are kept (old_pending's, until its delivery is gone).
    assert_eq!(
        count(
            &app,
            "SELECT COUNT(*) FROM transfer_events WHERE id='old_pending'"
        )
        .await,
        1
    );
    let second = maintenance::prune(&app).await.unwrap();
    assert_eq!((second.deliveries, second.events), (1, 1));
    assert_eq!(count(&app, "SELECT COUNT(*) FROM transfer_events").await, 2);
    assert_eq!(count(&app, "SELECT COUNT(*) FROM access").await, 2);
    // Everything recent is intact, and pruning is idempotent.
    assert_eq!(maintenance::prune(&app).await.unwrap(), Default::default());
}
