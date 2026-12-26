//! Retention: expired and old rows are deleted in bounded batches, current ones are kept, and a
//! transfer stays while a delivery of it is owed.
mod common;
use common::*;
use payroof::{
    App, delivery::queue, maintenance, maintenance::lifecycle, maintenance::stats, time::now,
};

const DAY: i64 = 86_400;

/// An app with one record (`id` 1) of one project, ready on its chain.
async fn seeded() -> App {
    let app = app(settings()).await;
    ready(&app).await;
    let token = bip32(&app, "shop", 1).await;
    put(&app, "shop", &token, "ORDER-1").await;
    app
}

async fn webhook(app: &App) {
    run(
        app,
        "INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at)
         VALUES('wh',1,'https://x','[]','x',0)",
    )
    .await;
}

/// A transfer of record 1 at block 1 in `state`.
async fn transfer(app: &App, id: &str, state: &str, orphaned_at: Option<i64>) {
    sqlx::query(
        "INSERT INTO transfers(id,project_id,record_id,chain_id,asset,address,sender,
                               transaction_id,event_index,amount,state,block_height,block_hash,
                               block_time,orphaned_at)
         SELECT ?1,1,1,id,'a','0xa','0xf',?1,0,'1',?2,1,'0xb',0,?3 FROM chain_state",
    )
    .bind(id)
    .bind(state)
    .bind(orphaned_at)
    .execute(&app.db)
    .await
    .unwrap();
    run(
        app,
        "UPDATE addresses SET open_transfers=open_transfers+1 WHERE id=1",
    )
    .await;
}

/// An event of `transfer` and its delivery to the webhook.
async fn event(
    app: &App,
    id: &str,
    transfer: &str,
    created: i64,
    sent: Option<i64>,
    failed: Option<i64>,
) {
    sqlx::query("INSERT INTO transfer_events VALUES(?,?,'seen','{}',?)")
        .bind(id)
        .bind(transfer)
        .bind(created)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at,sent_at,
                                        failed_at)
         VALUES('wh',?,?,'seen',?,?,?)",
    )
    .bind(id)
    .bind(transfer)
    .bind(created)
    .bind(sent)
    .bind(failed)
    .execute(&app.db)
    .await
    .unwrap();
}

#[tokio::test]
async fn expired_rows_are_deleted_in_batches_and_current_ones_stay() {
    let app = seeded().await;
    let now = now();
    // More than two batches of proofs expired long ago.
    run(
        &app,
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<2499)
         INSERT INTO altcha_replay(fingerprint,purpose,expires_at)
         SELECT randomblob(32),'project',1 FROM n",
    )
    .await;
    // One that is current, one expired a moment ago (inside the clock-skew grace).
    for expires in [now + 60, now - 10] {
        sqlx::query("INSERT INTO altcha_replay(fingerprint,purpose,expires_at) VALUES(randomblob(32),'project',?)")
            .bind(expires).execute(&app.db).await.unwrap();
    }
    // A pairing expired two days ago, one that expired an hour ago (kept a day, so late clients
    // are told it is gone), and a live one; same for recovery challenges.
    for expires in [now - 2 * DAY, now - 3_600, now + 300] {
        sqlx::query("INSERT INTO pairings(id_hash,poll_hash,name,permissions_json,status,expires_at) VALUES(randomblob(32),randomblob(32),'n','[]','pending',?)")
            .bind(expires).execute(&app.db).await.unwrap();
        sqlx::query("INSERT INTO recovery_challenges(id_hash,project_id,challenge,expires_at) VALUES(randomblob(32),1,'c',?)")
            .bind(expires).execute(&app.db).await.unwrap();
    }
    let pruned = maintenance::prune(&app).await.unwrap();
    assert_eq!(
        pruned.expired,
        2_500 + 1 + 1,
        "proofs, one pairing, one challenge"
    );
    for (sql, left) in [
        ("SELECT COUNT(*) FROM altcha_replay", 2),
        ("SELECT COUNT(*) FROM pairings", 2),
        ("SELECT COUNT(*) FROM recovery_challenges", 2),
    ] {
        assert_eq!(number(&app, sql).await, left, "{sql}");
    }
    assert_eq!(maintenance::prune(&app).await.unwrap(), Default::default());
}

#[tokio::test]
async fn old_deliveries_events_and_revoked_access_age_out() {
    let app = seeded().await;
    webhook(&app).await;
    let now = now();
    let old = now - 15 * DAY; // delivery retention is 14 days
    let recent = now - DAY;
    transfer(&app, "tr_1", "seen", None).await;
    for (id, created, sent, failed) in [
        ("old_sent", old, Some(old), None),
        ("old_failed", old, None, Some(old)),
        ("old_pending", old, None, None),
        ("recent_sent", recent, Some(recent), None),
        ("recent_pending", recent, None, None),
    ] {
        event(&app, id, "tr_1", created, sent, failed).await;
    }
    // An old event nothing refers to.
    run(
        &app,
        "INSERT INTO transfer_events VALUES('unused','tr_1','seen','{}',1)",
    )
    .await;
    for (id, revoked) in [
        ("acc_old", Some(now - 31 * DAY)),
        ("acc_recent", Some(now - DAY)),
    ] {
        sqlx::query("INSERT INTO access(id,project_id,secret_hash,name,permissions_json,created_at,revoked_at) VALUES(?,1,randomblob(32),'n','[]',0,?)")
            .bind(id).bind(revoked).execute(&app.db).await.unwrap();
    }

    let pruned = maintenance::prune(&app).await.unwrap();
    assert_eq!(
        (
            pruned.abandoned,
            pruned.deliveries,
            pruned.events,
            pruned.access
        ),
        (1, 3, 4, 1)
    );
    let left: Vec<String> =
        sqlx::query_scalar("SELECT event_id FROM webhook_deliveries ORDER BY id")
            .fetch_all(&app.db)
            .await
            .unwrap();
    assert_eq!(left, ["recent_sent", "recent_pending"]);
    assert_eq!(
        number(&app, "SELECT COUNT(*) FROM transfer_events").await,
        2
    );
    // The test's own credential and the recently revoked one.
    assert_eq!(number(&app, "SELECT COUNT(*) FROM access").await, 2);
    assert_eq!(maintenance::prune(&app).await.unwrap(), Default::default());
}

#[tokio::test]
async fn a_transfer_stays_while_a_delivery_is_owed_and_goes_when_it_expires() {
    let app = seeded().await;
    webhook(&app).await;
    run(&app, "UPDATE chain_state SET next_height=100000").await;
    transfer(&app, "tr_1", "confirmed", None).await;
    event(&app, "evt_1", "tr_1", now() - DAY, None, None).await;
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 0);
    assert_eq!(
        number(&app, "SELECT open_transfers FROM addresses").await,
        1
    );
    // Fourteen days after the event the delivery is given up, and nothing holds the row.
    let old = now() - 15 * DAY;
    for sql in [
        "UPDATE webhook_deliveries SET created_at=?",
        "UPDATE transfer_events SET created_at=?",
    ] {
        sqlx::query(sql).bind(old).execute(&app.db).await.unwrap();
    }
    assert_eq!(queue::expire(&app).await.unwrap(), 1);
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 1);
    for sql in [
        "SELECT COUNT(*) FROM transfers",
        "SELECT COUNT(*) FROM transfer_events",
        "SELECT COUNT(*) FROM webhook_deliveries",
        "SELECT open_transfers FROM addresses",
    ] {
        assert_eq!(number(&app, sql).await, 0, "{sql}");
    }
}

#[tokio::test]
async fn transfers_a_reorg_can_still_reach_and_fresh_orphans_stay() {
    let app = seeded().await;
    transfer(&app, "tr_recent", "confirmed", None).await;
    transfer(&app, "tr_orphan", "orphaned", Some(now() - 3_600)).await;
    transfer(&app, "tr_seen", "seen", None).await;
    // Block 1 is still among the kept blocks.
    run(&app, "UPDATE chain_state SET next_height=10").await;
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 0);
    run(&app, "UPDATE chain_state SET next_height=100000").await;
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 1);
    run(
        &app,
        "UPDATE transfers SET orphaned_at=0 WHERE id='tr_orphan'",
    )
    .await;
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 1);
    let left: Vec<String> = sqlx::query_scalar("SELECT id FROM transfers")
        .fetch_all(&app.db)
        .await
        .unwrap();
    assert_eq!(left, ["tr_seen"]);
}

#[tokio::test]
async fn the_report_shows_counts_the_oldest_expired_and_the_slowest_chain() {
    let mut settings = settings();
    settings["chains"] = serde_json::json!([
        chain(CHAIN, "http://127.0.0.1:1"),
        chain(OTHER_CHAIN, "http://127.0.0.1:1")
    ]);
    let app = app(settings).await;
    ready(&app).await;
    let token = bip32(&app, "shop", 1).await;
    for reference in ["a", "b", "c"] {
        put(&app, "shop", &token, reference).await;
    }
    sqlx::query("UPDATE addresses SET watch_until=? WHERE reference<>'c'")
        .bind(now() - 100)
        .execute(&app.db)
        .await
        .unwrap();
    assert_eq!(lifecycle::expire(&app).await.unwrap(), 2);
    sqlx::query("UPDATE chain_state SET final_time=CASE chain WHEN ? THEN 5 ELSE 9 END")
        .bind(OTHER_CHAIN)
        .execute(&app.db)
        .await
        .unwrap();
    let report = stats::gather(&app).await.unwrap();
    assert_eq!((report.permanent, report.unpaid, report.expired), (0, 3, 2));
    assert_eq!(report.unpaid_limit, app.config.addresses.server_unpaid);
    assert!((100..110).contains(&report.oldest_expired_seconds.unwrap()));
    assert_eq!(report.holding_back, OTHER_CHAIN);
    stats::log(&app, &mut None).await.unwrap();
    maintenance::vacuum(&app).await.unwrap();
}
