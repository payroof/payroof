//! The delivery queue. Every change is made inside the caller's transaction, so an event and the
//! deliveries it causes are committed together, and order survives any crash: among the
//! deliveries of one transfer to one webhook only the oldest unfinished one has a
//! `next_attempt_at`, and the next is promoted by the transaction that finishes it.
use crate::{App, time::now};
use sqlx::{Row, SqliteConnection};
use std::collections::BTreeSet;

/// Pending deliveries created at or before `?1`, oldest first.
pub const EXPIRED_DELIVERIES: &str = "SELECT id,webhook_id,transfer_id FROM webhook_deliveries
     WHERE sent_at IS NULL AND failed_at IS NULL AND created_at<=? ORDER BY created_at LIMIT ?";
/// The oldest unfinished delivery of a (transfer, webhook) pair becomes due.
pub const PROMOTE: &str = "UPDATE webhook_deliveries SET next_attempt_at=?1 WHERE id=
     (SELECT id FROM webhook_deliveries
      WHERE transfer_id=?2 AND webhook_id=?3 AND sent_at IS NULL AND failed_at IS NULL
      ORDER BY id LIMIT 1) AND next_attempt_at IS NULL";
/// A receiver is looked at when its earliest delivery is due and its pause is over.
pub const RESCHEDULE: &str = "UPDATE webhooks SET next_attempt_at=MAX(
       (SELECT MIN(next_attempt_at) FROM webhook_deliveries
        WHERE webhook_id=webhooks.id AND next_attempt_at IS NOT NULL),
       COALESCE(paused_until,0)) WHERE id=?";
/// Rows one expiry transaction gives up.
const BATCH: i64 = 1_000;

/// Queues `event` for every webhook of `project_id` that subscribed to it.
pub async fn enqueue(
    db: &mut SqliteConnection,
    project_id: i64,
    transfer_id: &str,
    event_id: &str,
    event: &str,
) -> anyhow::Result<()> {
    let webhooks = sqlx::query("SELECT id,events_json FROM webhooks WHERE project_id=?")
        .bind(project_id)
        .fetch_all(&mut *db)
        .await?;
    for webhook in webhooks {
        let events: Vec<String> = serde_json::from_str(webhook.get("events_json"))?;
        if events.iter().any(|e| e == event) {
            insert(db, webhook.get("id"), transfer_id, event_id, event).await?;
        }
    }
    Ok(())
}

/// Queues the `orphaned` retraction of a transfer for every webhook that may know one of its
/// `seen` events: delivered, still pending, or given up after at least one attempt (the answer
/// may have been lost), and not already followed by an `orphaned`.
pub async fn retract(
    db: &mut SqliteConnection,
    transfer_id: &str,
    event_id: &str,
) -> anyhow::Result<()> {
    let webhooks: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT s.webhook_id FROM webhook_deliveries s
         WHERE s.transfer_id=? AND s.event='seen' AND (s.failed_at IS NULL OR s.attempts>0)
           AND NOT EXISTS(SELECT 1 FROM webhook_deliveries o
                          WHERE o.transfer_id=s.transfer_id AND o.webhook_id=s.webhook_id
                            AND o.event='orphaned' AND o.id>s.id)",
    )
    .bind(transfer_id)
    .fetch_all(&mut *db)
    .await?;
    for webhook in webhooks {
        insert(db, &webhook, transfer_id, event_id, "orphaned").await?;
    }
    Ok(())
}

async fn insert(
    db: &mut SqliteConnection,
    webhook_id: &str,
    transfer_id: &str,
    event_id: &str,
    event: &str,
) -> anyhow::Result<()> {
    sqlx::query(
        "INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at)
         VALUES(?,?,?,?,?)",
    )
    .bind(webhook_id)
    .bind(event_id)
    .bind(transfer_id)
    .bind(event)
    .bind(now())
    .execute(&mut *db)
    .await?;
    promote(db, webhook_id, transfer_id).await?;
    reschedule(db, webhook_id).await
}

async fn promote(
    db: &mut SqliteConnection,
    webhook_id: &str,
    transfer_id: &str,
) -> anyhow::Result<()> {
    sqlx::query(PROMOTE)
        .bind(now())
        .bind(transfer_id)
        .bind(webhook_id)
        .execute(db)
        .await?;
    Ok(())
}

pub async fn reschedule(db: &mut SqliteConnection, webhook_id: &str) -> anyhow::Result<()> {
    sqlx::query(RESCHEDULE).bind(webhook_id).execute(db).await?;
    Ok(())
}

/// Ends a delivery, accepted or given up, and lets the next event of its transfer go. The caller
/// reschedules the webhook.
pub async fn finish(
    db: &mut SqliteConnection,
    delivery: i64,
    webhook_id: &str,
    transfer_id: &str,
    accepted: bool,
) -> anyhow::Result<()> {
    let time = now();
    sqlx::query(
        "UPDATE webhook_deliveries SET sent_at=?,failed_at=?,next_attempt_at=NULL WHERE id=?",
    )
    .bind(accepted.then_some(time))
    .bind((!accepted).then_some(time))
    .bind(delivery)
    .execute(&mut *db)
    .await?;
    promote(db, webhook_id, transfer_id).await
}

/// Gives up every delivery whose event is older than the retention period, in bounded batches.
pub async fn expire(app: &App) -> anyhow::Result<u64> {
    let mut total = 0;
    loop {
        let mut tx = crate::db::write(&app.db).await?;
        let rows = sqlx::query(EXPIRED_DELIVERIES)
            .bind(now() - app.config.retention.delivery_seconds())
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await?;
        if rows.is_empty() {
            return Ok(total);
        }
        let mut webhooks = BTreeSet::new();
        for row in &rows {
            let webhook: String = row.get("webhook_id");
            finish(
                &mut tx,
                row.get("id"),
                &webhook,
                row.get("transfer_id"),
                false,
            )
            .await?;
            webhooks.insert(webhook);
        }
        for webhook in webhooks {
            reschedule(&mut tx, &webhook).await?;
        }
        tx.commit().await?;
        total += rows.len() as u64;
    }
}
