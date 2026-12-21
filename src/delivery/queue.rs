//! Queues deliveries. Called inside the transaction that records the event, so an event and
//! the deliveries it caused are committed together or not at all.
use crate::time::now;
use sqlx::{Row, Sqlite, Transaction};

/// Queues `event` for every webhook of `project_id` that subscribed to it.
pub async fn enqueue(
    tx: &mut Transaction<'_, Sqlite>,
    project_id: i64,
    transfer_id: &str,
    event_id: &str,
    event: &str,
) -> anyhow::Result<()> {
    let webhooks = sqlx::query("SELECT id,events_json FROM webhooks WHERE project_id=?")
        .bind(project_id)
        .fetch_all(&mut **tx)
        .await?;
    for webhook in webhooks {
        let events: Vec<String> = serde_json::from_str(webhook.get("events_json"))?;
        if events.iter().any(|e| e == event) {
            insert(tx, webhook.get("id"), transfer_id, event_id, event).await?;
        }
    }
    Ok(())
}

/// Queues the `orphaned` retraction of a transfer for every webhook that was (or is about to
/// be) told about one of its `seen` events: delivered or still pending, but not given up, and
/// not already followed by an `orphaned` delivery. A webhook that never received a `seen` is
/// told nothing. The delivery order of a webhook guarantees the retraction arrives after the
/// `seen` it retracts, even if that `seen` is still waiting for a retry.
pub async fn retract(
    tx: &mut Transaction<'_, Sqlite>,
    transfer_id: &str,
    event_id: &str,
) -> anyhow::Result<()> {
    let webhooks: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT s.webhook_id FROM webhook_deliveries s
         WHERE s.transfer_id=? AND s.event='seen' AND s.failed_at IS NULL
           AND NOT EXISTS(SELECT 1 FROM webhook_deliveries o
                          WHERE o.transfer_id=s.transfer_id AND o.webhook_id=s.webhook_id
                            AND o.event='orphaned' AND o.id>s.id)",
    )
    .bind(transfer_id)
    .fetch_all(&mut **tx)
    .await?;
    for webhook in webhooks {
        insert(tx, &webhook, transfer_id, event_id, "orphaned").await?;
    }
    Ok(())
}

async fn insert(
    tx: &mut Transaction<'_, Sqlite>,
    webhook_id: &str,
    transfer_id: &str,
    event_id: &str,
    event: &str,
) -> anyhow::Result<()> {
    let now = now();
    sqlx::query(
        "INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at)
         VALUES(?,?,?,?,?)",
    )
    .bind(webhook_id)
    .bind(event_id)
    .bind(transfer_id)
    .bind(event)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    // An idle receiver becomes due now; one that is backing off keeps its schedule.
    sqlx::query("UPDATE webhooks SET next_attempt_at=COALESCE(next_attempt_at,?) WHERE id=?")
        .bind(now)
        .bind(webhook_id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}
