//! The delivery loop body: which receivers are due, one attempt, and what its outcome means.
//!
//! A receiver that refuses an event delays only that event and its successors. One that is
//! unavailable is paused and probed with a different due event each time, so one event that
//! makes it time out cannot starve the others.
use super::{queue, relay::Envelope, ssrf};
use crate::{App, security::secret::open, time::now};
use futures_util::{StreamExt, stream};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use zeroize::Zeroizing;

/// Receivers served per tick, earliest due first.
const RECEIVERS_PER_TICK: i64 = 32;
/// Most deliveries one receiver gets per tick, so one busy receiver cannot take a whole tick.
const PER_RECEIVER: usize = 10;
/// Receivers served at once.
const PARALLEL_RECEIVERS: usize = 8;
/// The first pause and back-off, in seconds; doubles with each step.
const BASE_DELAY: i64 = 10;
/// No pause or back-off is longer.
const MAX_DELAY: i64 = 3_600;

pub const DUE_RECEIVERS: &str = "SELECT id,url,secret_ciphertext FROM webhooks
     WHERE next_attempt_at<=? ORDER BY next_attempt_at LIMIT ?";
/// The due delivery of a receiver that was tried the longest ago.
pub const DUE_DELIVERY: &str =
    "SELECT d.id,d.transfer_id,d.event_id,d.attempts,d.created_at,e.payload_json
     FROM webhook_deliveries d JOIN transfer_events e ON e.id=d.event_id
     JOIN webhooks w ON w.id=d.webhook_id
     WHERE d.webhook_id=?1 AND d.next_attempt_at<=?2 AND COALESCE(w.paused_until,0)<=?2
     ORDER BY d.next_attempt_at,d.id LIMIT 1";
/// Events held back by an unavailable receiver, once it answers again.
pub const RELEASE: &str = "UPDATE webhook_deliveries SET next_attempt_at=?1
     WHERE webhook_id=?2 AND next_attempt_at>?1 AND unavailable=1";

/// What an attempt says about the receiver and the event.
#[derive(Clone, Copy)]
enum Answer {
    Accepted,
    /// The receiver answered and does not want this event now.
    Refused(u16),
    /// Nothing to be had from the receiver: the status, if it answered at all.
    Unavailable(Option<u16>),
}
impl Answer {
    fn of(status: Option<u16>) -> Self {
        match status {
            Some(200..=299) => Self::Accepted,
            None | Some(429 | 502 | 503 | 504) => Self::Unavailable(status),
            Some(status) => Self::Refused(status),
        }
    }
}

/// One delivery about to be attempted.
struct Delivery {
    id: i64,
    webhook: String,
    transfer: String,
    event: String,
    body: String,
    attempts: i64,
}

/// Serves the receivers that are due. Receivers are independent: a slow, failing or broken one
/// delays only its own deliveries. The work per tick is bounded by
/// `RECEIVERS_PER_TICK * PER_RECEIVER`, however many deliveries are queued.
pub async fn tick(app: &App) -> anyhow::Result<()> {
    let due = sqlx::query(DUE_RECEIVERS)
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

/// Delivers a receiver's due events until it is unavailable, nothing is due or the tick's share
/// is used up.
async fn serve(app: &App, receiver: SqliteRow) -> anyhow::Result<()> {
    let webhook: String = receiver.get("id");
    for _ in 0..PER_RECEIVER {
        let Some(row) = sqlx::query(DUE_DELIVERY)
            .bind(&webhook)
            .bind(now())
            .fetch_optional(&app.db)
            .await?
        else {
            let mut tx = crate::db::write(&app.db).await?;
            queue::reschedule(&mut tx, &webhook).await?;
            tx.commit().await?;
            return Ok(());
        };
        let delivery = Delivery {
            id: row.get("id"),
            webhook: webhook.clone(),
            transfer: row.get("transfer_id"),
            event: row.get("event_id"),
            body: row.get("payload_json"),
            attempts: row.get("attempts"),
        };
        if row.get::<i64, _>("created_at") + app.config.retention.delivery_seconds() <= now() {
            give_up(app, &delivery).await?;
        } else if !attempt(app, &receiver, delivery).await? {
            return Ok(());
        }
    }
    // Still busy: behind the other receivers that are due.
    sqlx::query("UPDATE webhooks SET next_attempt_at=?1 WHERE id=?2 AND next_attempt_at<?1")
        .bind(now())
        .bind(&webhook)
        .execute(&app.db)
        .await?;
    Ok(())
}

async fn give_up(app: &App, delivery: &Delivery) -> anyhow::Result<()> {
    let mut tx = crate::db::write(&app.db).await?;
    queue::finish(
        &mut tx,
        delivery.id,
        &delivery.webhook,
        &delivery.transfer,
        false,
    )
    .await?;
    queue::reschedule(&mut tx, &delivery.webhook).await?;
    tx.commit().await?;
    Ok(())
}

/// The signing secret; an error means the stored delivery or receiver is corrupt.
fn secret(
    app: &App,
    receiver: &SqliteRow,
    delivery: &Delivery,
) -> anyhow::Result<Zeroizing<[u8; 32]>> {
    let _: serde_json::Value = serde_json::from_str(&delivery.body)?;
    let secret = open(
        &app.master,
        crate::http::webhooks::aad(&delivery.webhook).as_bytes(),
        receiver.get("secret_ciphertext"),
    )?;
    Ok(Zeroizing::new(
        crate::crypto::webhook::decode_webhook_secret(std::str::from_utf8(&secret)?)?,
    ))
}

/// One attempt; whether the receiver should get more in this tick.
async fn attempt(app: &App, receiver: &SqliteRow, delivery: Delivery) -> anyhow::Result<bool> {
    // Persisted-state corruption is not a network outage: this delivery alone is given up.
    let secret = match secret(app, receiver, &delivery) {
        Ok(secret) => secret,
        Err(error) => {
            tracing::error!(event = %delivery.event, webhook = %delivery.webhook, %error,
                "stored delivery is unreadable and was given up");
            give_up(app, &delivery).await?;
            return Ok(true);
        }
    };
    let attempts = delivery.attempts + 1;
    let timestamp = now();
    // Recorded before the request leaves: after a crash the event still counts as possibly
    // received, and is not sent again before its back-off.
    let recorded = sqlx::query(
        "UPDATE webhook_deliveries SET attempts=?,attempted_at=?,next_attempt_at=?
         WHERE id=? AND next_attempt_at IS NOT NULL",
    )
    .bind(attempts)
    .bind(timestamp)
    .bind(timestamp + backoff(attempts)?)
    .bind(delivery.id)
    .execute(&app.db)
    .await?
    .rows_affected();
    if recorded == 0 {
        return Ok(true);
    }
    let answer = Answer::of(
        send(app, receiver.get("url"), &delivery, &secret, timestamp)
            .await
            .ok()
            .flatten(),
    );
    let mut tx = crate::db::write(&app.db).await?;
    settle(&mut tx, &delivery, attempts, answer).await?;
    queue::reschedule(&mut tx, &delivery.webhook).await?;
    tx.commit().await?;
    crate::workers::heartbeat(app, "delivery", true).await;
    Ok(!matches!(answer, Answer::Unavailable(_)))
}

/// The receiver's status, or none if it did not answer.
async fn send(
    app: &App,
    url: &str,
    delivery: &Delivery,
    secret: &[u8; 32],
    timestamp: i64,
) -> anyhow::Result<Option<u16>> {
    let signature =
        crate::crypto::webhook::sign_webhook(secret, timestamp, delivery.body.as_bytes());
    let headers = [
        ("content-type", "application/json".to_string()),
        ("payroof-id", delivery.event.clone()),
        ("payroof-timestamp", timestamp.to_string()),
        ("payroof-signature", signature),
    ];
    if let Some(relay) = &app.relay {
        let envelope = Envelope {
            url: url.into(),
            headers: headers.map(|(name, value)| (name.into(), value)).into(),
            body: delivery.body.clone(),
        };
        return relay.post(&envelope, app.attempt_timeout).await;
    }
    let (client, url) = ssrf::client(url, app.config.development, app.attempt_timeout).await?;
    let mut request = client.post(url).body(delivery.body.clone());
    for (name, value) in headers {
        request = request.header(name, value);
    }
    Ok(Some(request.send().await?.status().as_u16()))
}

async fn settle(
    db: &mut SqliteConnection,
    delivery: &Delivery,
    attempts: i64,
    answer: Answer,
) -> anyhow::Result<()> {
    // The receiver may have been deleted while the attempt was in flight.
    let Some(row) = sqlx::query("SELECT failures,last_failed FROM webhooks WHERE id=?")
        .bind(&delivery.webhook)
        .fetch_optional(&mut *db)
        .await?
    else {
        return Ok(());
    };
    let failures: i64 = row.get("failures");
    let status = match answer {
        Answer::Accepted => None,
        Answer::Refused(status) => Some(status),
        Answer::Unavailable(status) => status,
    };
    sqlx::query("UPDATE webhook_deliveries SET last_status=?,unavailable=? WHERE id=?")
        .bind(status.map(i64::from))
        .bind(matches!(answer, Answer::Unavailable(_)))
        .bind(delivery.id)
        .execute(&mut *db)
        .await?;
    let time = now();
    match answer {
        Answer::Accepted => {
            queue::finish(db, delivery.id, &delivery.webhook, &delivery.transfer, true).await?;
            // Several different events had found it unavailable: it was down, and is back.
            if failures >= 2 {
                sqlx::query(RELEASE)
                    .bind(time)
                    .bind(&delivery.webhook)
                    .execute(&mut *db)
                    .await?;
            }
            sqlx::query(
                "UPDATE webhooks SET failures=0,paused_until=NULL,last_failed=NULL WHERE id=?",
            )
            .bind(&delivery.webhook)
            .execute(db)
            .await?;
        }
        Answer::Refused(_) => {
            retry_at(db, delivery.id, time + backoff(attempts)?).await?;
        }
        Answer::Unavailable(_) => {
            let same = row.get::<Option<i64>, _>("last_failed") == Some(delivery.id);
            let failures = if failures == 0 || same {
                retry_at(db, delivery.id, time + backoff(attempts)?).await?;
                1
            } else {
                // To the back of the queue: everything due now goes first.
                retry_at(db, delivery.id, time + 1).await?;
                failures + 1
            };
            sqlx::query("UPDATE webhooks SET failures=?,paused_until=?,last_failed=? WHERE id=?")
                .bind(failures)
                .bind(time + backoff(failures)?)
                .bind(delivery.id)
                .bind(&delivery.webhook)
                .execute(db)
                .await?;
        }
    }
    Ok(())
}

async fn retry_at(db: &mut SqliteConnection, delivery: i64, time: i64) -> anyhow::Result<()> {
    sqlx::query("UPDATE webhook_deliveries SET next_attempt_at=? WHERE id=?")
        .bind(time)
        .bind(delivery)
        .execute(db)
        .await?;
    Ok(())
}

/// Seconds to wait at step `n` (from 1): exponential, never above [`MAX_DELAY`], with up to 25 %
/// jitter downwards so that receivers that failed together do not retry together.
fn backoff(n: i64) -> anyhow::Result<i64> {
    let delay = (BASE_DELAY << (n - 1).clamp(0, 16)).min(MAX_DELAY);
    let random = u16::from_be_bytes(crate::security::secret::random::<2>()?);
    Ok(delay - i64::from(random) % (delay / 4 + 1))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delays_grow_then_cap_with_bounded_jitter() {
        for _ in 0..1000 {
            let delay = |n| backoff(n).unwrap();
            assert!((8..=10).contains(&delay(1)));
            assert!((15..=20).contains(&delay(2)));
            for n in [10, 12, 100, i64::MAX] {
                assert!((2_700..=MAX_DELAY).contains(&delay(n)));
            }
        }
    }
    #[test]
    fn answers() {
        assert!(matches!(Answer::of(Some(204)), Answer::Accepted));
        for status in [None, Some(429), Some(502), Some(503), Some(504)] {
            assert!(matches!(Answer::of(status), Answer::Unavailable(_)));
        }
        for status in [302, 400, 404, 500, 501] {
            assert!(matches!(Answer::of(Some(status)), Answer::Refused(_)));
        }
    }
}
