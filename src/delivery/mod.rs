pub mod ssrf;
use crate::{App, security::secret::open, time::now};
use futures_util::{StreamExt, stream};
use sqlx::{Row, sqlite::SqliteRow};
use std::{collections::BTreeMap, time::Duration};
/// Due deliveries read per tick.
const BATCH: i64 = 100;
/// Most deliveries one webhook gets per tick, so one busy receiver cannot take a whole tick.
const PER_WEBHOOK: usize = 10;
/// Webhooks delivered to at once. Each webhook's events still go out one at a time, in order.
const PARALLEL_WEBHOOKS: usize = 8;
/// Delivers due events. Webhooks are independent: a slow, failing or broken receiver
/// delays only its own events, never another project's.
pub async fn tick(app: &App) -> anyhow::Result<()> {
    let rows = sqlx::query(
        "SELECT d.webhook_id,d.event_id,d.attempts,w.url,w.secret_ciphertext,e.payload_json
         FROM webhook_deliveries d JOIN webhooks w ON w.id=d.webhook_id
         JOIN transfer_events e ON e.id=d.event_id
         WHERE d.sent_at IS NULL AND d.failed_at IS NULL AND d.next_attempt_at<=?
         ORDER BY d.next_attempt_at LIMIT ?",
    )
    .bind(now())
    .bind(BATCH)
    .fetch_all(&app.db)
    .await?;
    let mut webhooks: BTreeMap<String, Vec<SqliteRow>> = BTreeMap::new();
    for r in rows {
        let queue = webhooks.entry(r.get("webhook_id")).or_default();
        if queue.len() < PER_WEBHOOK {
            queue.push(r);
        }
    }
    let results: Vec<anyhow::Result<()>> = stream::iter(webhooks.into_values())
        .map(|queue| deliver_queue(app, queue))
        .buffer_unordered(PARALLEL_WEBHOOKS)
        .collect()
        .await;
    results.into_iter().collect()
}
/// One webhook's due events, oldest first. Stops at the first failed attempt: the
/// receiver is likely down, and its other events keep their own schedule.
async fn deliver_queue(app: &App, queue: Vec<SqliteRow>) -> anyhow::Result<()> {
    for r in queue {
        if !deliver(app, &r).await? {
            break;
        }
    }
    Ok(())
}
/// One attempt; whether the receiver accepted it.
async fn deliver(app: &App, r: &SqliteRow) -> anyhow::Result<bool> {
    let wid: String = r.get("webhook_id");
    let eid: String = r.get("event_id");
    let body: String = r.get("payload_json");
    let url: String = r.get("url");
    let timestamp = now();
    // Persisted-state corruption is not a network outage: the delivery is marked failed
    // at once instead of retried, and the error fails the tick so it is logged visibly.
    let secret = (|| {
        let _: serde_json::Value = serde_json::from_str(&body)?;
        let secret = open(
            &app.master,
            crate::http::webhooks::aad(&wid).as_bytes(),
            r.get("secret_ciphertext"),
        )?;
        crate::crypto::webhook::decode_webhook_secret(std::str::from_utf8(&secret)?)
    })();
    let secret = match secret {
        Ok(secret) => zeroize::Zeroizing::new(secret),
        Err(error) => {
            sqlx::query(
                "UPDATE webhook_deliveries SET failed_at=? WHERE webhook_id=? AND event_id=?",
            )
            .bind(now())
            .bind(&wid)
            .bind(&eid)
            .execute(&app.db)
            .await?;
            return Err(error.context(format!("stored delivery {eid} for {wid} is unreadable")));
        }
    };
    let result = async {
        let http =
            ssrf::webhook_client(&url, app.config.development, Duration::from_secs(10)).await?;
        let response = http
            .post(&url)
            .header("content-type", "application/json")
            .header("payroof-id", &eid)
            .header("payroof-timestamp", timestamp)
            .header(
                "payroof-signature",
                crate::crypto::webhook::sign_webhook(&*secret, timestamp, body.as_bytes()),
            )
            .body(body)
            .send()
            .await?;
        Ok::<_, anyhow::Error>(response.status().as_u16())
    }
    .await;
    let status = result.ok().map(i64::from);
    let attempts = r.get::<i64, _>("attempts") + 1;
    let success = status.is_some_and(|s| (200..300).contains(&s));
    let base = (5i64.saturating_mul(1i64 << attempts.min(12))).min(2880);
    let jitter =
        i64::from(u16::from_be_bytes(crate::security::secret::random::<2>()?)) % (base / 4 + 1);
    let delay = base + jitter;
    sqlx::query(
        "UPDATE webhook_deliveries SET attempts=?,last_status=?,sent_at=?,failed_at=?,next_attempt_at=?
         WHERE webhook_id=? AND event_id=?",
    )
    .bind(attempts)
    .bind(status)
    .bind(success.then_some(now()))
    .bind((!success && attempts >= 20).then_some(now()))
    .bind(now() + delay)
    .bind(&wid)
    .bind(&eid)
    .execute(&app.db)
    .await?;
    crate::workers::heartbeat(app, "delivery", true).await;
    Ok(success)
}
