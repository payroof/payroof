//! Transfer events: one row per state change, plus the webhook deliveries it causes.
use crate::{
    delivery::queue,
    security::secret::id,
    time::{now, rfc},
};
use serde_json::json;
use sqlx::{Row, SqliteConnection};

/// Records a state transition of a transfer and queues its deliveries. Called exactly once per
/// transition (`seen` on insert or revival, `confirmed`, `orphaned`), so a transfer that is seen,
/// orphaned and seen again has one event for each.
pub(super) async fn record(
    db: &mut SqliteConnection,
    transfer: &str,
    event: &str,
) -> anyhow::Result<()> {
    let r = sqlx::query(
        "SELECT t.project_id,t.asset,t.address,t.sender,t.transaction_id,t.amount,t.block_height,
                t.block_hash,t.block_time,p.project,a.reference,a.address_index,c.chain
         FROM transfers t
         JOIN projects p ON p.id=t.project_id
         JOIN addresses a ON a.id=t.record_id
         JOIN chain_state c ON c.id=t.chain_id WHERE t.id=?",
    )
    .bind(transfer)
    .fetch_one(&mut *db)
    .await?;
    let event_id = id("evt_")?;
    let payload = json!({
        "id": event_id, "event": event, "transfer": transfer,
        "project": r.get::<String,_>("project"),
        "reference": r.get::<String,_>("reference"),
        "chain": r.get::<String,_>("chain"),
        "asset": r.get::<String,_>("asset"),
        "address": r.get::<String,_>("address"),
        "from": r.get::<String,_>("sender"),
        "transaction": r.get::<String,_>("transaction_id"),
        "amount": r.get::<String,_>("amount"),
        "index": r.get::<i64,_>("address_index"),
        "block": {
            "height": r.get::<i64,_>("block_height").to_string(),
            "hash": r.get::<String,_>("block_hash"),
            "time": rfc(r.get("block_time"))
        }
    });
    sqlx::query(
        "INSERT INTO transfer_events(id,transfer_id,event,payload_json,created_at)
         VALUES(?,?,?,?,?)",
    )
    .bind(&event_id)
    .bind(transfer)
    .bind(event)
    .bind(payload.to_string())
    .bind(now())
    .execute(&mut *db)
    .await?;
    match event {
        "orphaned" => queue::retract(db, transfer, &event_id).await,
        _ => queue::enqueue(db, r.get("project_id"), transfer, &event_id, event).await,
    }
}
