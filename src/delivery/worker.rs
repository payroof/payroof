//! The delivery loop body: which receivers are due, one attempt, back-off.
use super::ssrf;
use crate::{App, security::secret::open, time::now};
use futures_util::{StreamExt, stream};
use sqlx::{Row, sqlite::SqliteRow};
use std::time::Duration;

/// Receivers served per tick, earliest due first.
const RECEIVERS_PER_TICK: i64 = 32;
/// Most deliveries one receiver gets per tick, so one busy receiver cannot take a whole tick.
const PER_RECEIVER: usize = 10;
/// Receivers served at once.
const PARALLEL_RECEIVERS: usize = 8;
/// Failed attempts after which a delivery is given up.
pub const MAX_ATTEMPTS: i64 = 20;
/// First retry delay in seconds; doubles per consecutive failure of the receiver.
const BASE_DELAY: i64 = 5;
/// The longest retry delay, in seconds.
const MAX_DELAY: i64 = 2880;
/// Time one delivery attempt may take.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(10);

/// Serves the receivers that are due. Receivers are independent: a slow, failing or broken one
/// delays only its own deliveries. Within a receiver, deliveries go out strictly in the order
/// they were queued, and the next one is only attempted after the previous one was delivered
/// or given up, so a transfer's `seen`, `orphaned` and `confirmed` never arrive out of order.
/// A failed attempt backs the whole receiver off; the work per tick is bounded by
/// `RECEIVERS_PER_TICK * PER_RECEIVER`, however many deliveries are queued.
pub async fn tick(app: &App) -> anyhow::Result<()> {
    let due = sqlx::query(
        "SELECT id,url,secret_ciphertext FROM webhooks
         WHERE next_attempt_at<=? ORDER BY next_attempt_at LIMIT ?",
    )
    .bind(now())
    .bind(RECEIVERS_PER_TICK)
    .fetch_all(&app.db)
    .await?;
    let results: Vec<anyhow::Result<()>> = stream::iter(due)
        .map(|receiver| serve(app, receiver))
        .buffer_unordered(PARALLEL_RECEIVERS)
        .collect()
        .await;
    results.into_iter().collect()
}

/// Delivers a receiver's queue head until it fails, the queue is empty or the tick's share is
/// used up (the receiver then stays due for the next tick).
async fn serve(app: &App, receiver: SqliteRow) -> anyhow::Result<()> {
    let id: String = receiver.get("id");
    for _ in 0..PER_RECEIVER {
        let head = sqlx::query(
            "SELECT d.id,d.event_id,d.attempts,e.payload_json
             FROM webhook_deliveries d JOIN transfer_events e ON e.id=d.event_id
             WHERE d.webhook_id=? AND d.sent_at IS NULL AND d.failed_at IS NULL
             ORDER BY d.id LIMIT 1",
        )
        .bind(&id)
        .fetch_optional(&app.db)
        .await?;
        let Some(head) = head else {
            // Drained. Checked and cleared in one statement: a delivery queued meanwhile wins.
            sqlx::query(
                "UPDATE webhooks SET next_attempt_at=NULL WHERE id=? AND NOT EXISTS(
                   SELECT 1 FROM webhook_deliveries
                   WHERE webhook_id=webhooks.id AND sent_at IS NULL AND failed_at IS NULL)",
            )
            .bind(&id)
            .execute(&app.db)
            .await?;
            return Ok(());
        };
        if !attempt(app, &receiver, &head).await? {
            return Ok(());
        }
    }
    Ok(())
}

/// One attempt; whether the receiver accepted it.
async fn attempt(app: &App, receiver: &SqliteRow, head: &SqliteRow) -> anyhow::Result<bool> {
    let webhook: String = receiver.get("id");
    let delivery: i64 = head.get("id");
    let event: String = head.get("event_id");
    let body: String = head.get("payload_json");
    let url: String = receiver.get("url");
    let timestamp = now();
    // Persisted-state corruption is not a network outage: the delivery is given up at once
    // instead of retried, and the error fails the tick so it is logged visibly.
    let secret = (|| {
        let _: serde_json::Value = serde_json::from_str(&body)?;
        let secret = open(
            &app.master,
            crate::http::webhooks::aad(&webhook).as_bytes(),
            receiver.get("secret_ciphertext"),
        )?;
        crate::crypto::webhook::decode_webhook_secret(std::str::from_utf8(&secret)?)
    })();
    let secret = match secret {
        Ok(secret) => zeroize::Zeroizing::new(secret),
        Err(error) => {
            sqlx::query("UPDATE webhook_deliveries SET failed_at=? WHERE id=?")
                .bind(now())
                .bind(delivery)
                .execute(&app.db)
                .await?;
            return Err(error.context(format!(
                "stored delivery {event} for {webhook} is unreadable"
            )));
        }
    };
    let result = async {
        let http = ssrf::webhook_client(&url, app.config.development, ATTEMPT_TIMEOUT).await?;
        let response = http
            .post(&url)
            .header("content-type", "application/json")
            .header("payroof-id", &event)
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
    let success = status.is_some_and(|s| (200..300).contains(&s));
    let attempts = head.get::<i64, _>("attempts") + 1;
    let finished = now();
    sqlx::query(
        "UPDATE webhook_deliveries SET attempts=?,last_status=?,sent_at=?,failed_at=? WHERE id=?",
    )
    .bind(attempts)
    .bind(status)
    .bind(success.then_some(finished))
    .bind((!success && attempts >= MAX_ATTEMPTS).then_some(finished))
    .bind(delivery)
    .execute(&app.db)
    .await?;
    if success {
        sqlx::query("UPDATE webhooks SET failures=0 WHERE id=? AND failures<>0")
            .bind(&webhook)
            .execute(&app.db)
            .await?;
    } else {
        // The receiver may have been deleted while the attempt was in flight: nothing to back off.
        let failures: Option<i64> = sqlx::query_scalar(
            "UPDATE webhooks SET failures=failures+1 WHERE id=? RETURNING failures",
        )
        .bind(&webhook)
        .fetch_optional(&app.db)
        .await?;
        if let Some(failures) = failures {
            sqlx::query("UPDATE webhooks SET next_attempt_at=? WHERE id=?")
                .bind(finished + retry_delay(failures)?)
                .bind(&webhook)
                .execute(&app.db)
                .await?;
        }
    }
    crate::workers::heartbeat(app, "delivery", true).await;
    Ok(success)
}

/// Seconds to wait after `failures` consecutive failures: exponential, capped, with up to 25%
/// jitter so receivers that failed together do not retry together.
fn retry_delay(failures: i64) -> anyhow::Result<i64> {
    let base = (BASE_DELAY << failures.clamp(0, 12)).min(MAX_DELAY);
    let random = u16::from_be_bytes(crate::security::secret::random::<2>()?);
    Ok(base + i64::from(random) % (base / 4 + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delays_grow_then_cap_with_bounded_jitter() {
        let delay = |failures| retry_delay(failures).unwrap();
        assert!((10..=12).contains(&delay(1)));
        assert!((20..=25).contains(&delay(2)));
        for failures in [10, 12, 100] {
            assert!((MAX_DELAY..=MAX_DELAY + MAX_DELAY / 4).contains(&delay(failures)));
        }
    }
}
