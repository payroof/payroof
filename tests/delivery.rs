//! Webhook delivery: ordering, back-off, fairness between receivers and bounded work per tick.
use payroof::{App, State, config::Config, delivery};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use zeroize::Zeroizing;

/// Event ids the receiver saw, in arrival order, and the statuses it answers with per event id.
#[derive(Default)]
struct Receiver {
    seen: Vec<String>,
    /// Remaining forced failures per event id; an event not listed is accepted.
    failing: BTreeMap<String, u32>,
}

async fn app() -> App {
    let db = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    // Only the delivery tables matter here, not full transfers.
    sqlx::query("PRAGMA foreign_keys=OFF")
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

/// A receiver that records `payroof-id` and fails events as instructed.
async fn receiver() -> (String, Arc<Mutex<Receiver>>) {
    let state: Arc<Mutex<Receiver>> = Arc::default();
    let shared = state.clone();
    let router = axum::Router::new().fallback(move |h: axum::http::HeaderMap| {
        let shared = shared.clone();
        async move {
            let id = h["payroof-id"].to_str().unwrap().to_string();
            let mut receiver = shared.lock().unwrap();
            receiver.seen.push(id.clone());
            match receiver.failing.get_mut(&id) {
                Some(left) if *left > 0 => {
                    *left -= 1;
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR
                }
                _ => axum::http::StatusCode::NO_CONTENT,
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, state)
}

async fn webhook(app: &App, id: &str, url: &str) {
    let secret = payroof::security::secret::id("whsec_").unwrap();
    let sealed = payroof::security::secret::seal(
        &app.master,
        payroof::http::webhooks::aad(id).as_bytes(),
        secret.as_bytes(),
    )
    .unwrap();
    sqlx::query("INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at) VALUES(?,1,?,'[\"seen\",\"confirmed\"]',?,0)")
        .bind(id)
        .bind(url)
        .bind(sealed)
        .execute(&app.db)
        .await
        .unwrap();
}

/// Queues a delivery of a new event `event_id` of `transfer`, as the scanner does.
async fn queue(app: &App, webhook: &str, transfer: &str, event: &str, event_id: &str) {
    let mut tx = payroof::db::write(&app.db).await.unwrap();
    // Shared by receivers: the first delivery inserts the event.
    sqlx::query("INSERT OR IGNORE INTO transfer_events(id,transfer_id,event,payload_json,created_at) VALUES(?,?,?,?,0)")
        .bind(event_id)
        .bind(transfer)
        .bind(event)
        .bind(format!("{{\"id\":\"{event_id}\"}}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at) VALUES(?,?,?,?,?)")
        .bind(webhook)
        .bind(event_id)
        .bind(transfer)
        .bind(event)
        .bind(payroof::time::now())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("UPDATE webhooks SET next_attempt_at=COALESCE(next_attempt_at,0) WHERE id=?")
        .bind(webhook)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn make_due(app: &App, webhook: &str) {
    sqlx::query("UPDATE webhooks SET next_attempt_at=0 WHERE id=?")
        .bind(webhook)
        .execute(&app.db)
        .await
        .unwrap();
}

async fn scalar(app: &App, sql: &'static str, webhook: &str) -> Option<i64> {
    sqlx::query_scalar(sql)
        .bind(webhook)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

fn seen(receiver: &Arc<Mutex<Receiver>>) -> Vec<String> {
    receiver.lock().unwrap().seen.clone()
}

#[tokio::test]
async fn a_failed_delivery_holds_back_everything_behind_it_until_it_is_delivered() {
    let app = app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    // A transfer's seen -> orphaned -> seen, and an unrelated transfer queued after them.
    for (transfer, event, id) in [
        ("tr_1", "seen", "evt_1"),
        ("tr_1", "orphaned", "evt_2"),
        ("tr_1", "seen", "evt_3"),
        ("tr_2", "seen", "evt_4"),
    ] {
        queue(&app, "wh", transfer, event, id).await;
    }
    receiver.lock().unwrap().failing.insert("evt_1".into(), 1);

    delivery::tick(&app).await.unwrap();
    assert_eq!(seen(&receiver), ["evt_1"], "later events are not attempted");
    let failures = scalar(&app, "SELECT failures FROM webhooks WHERE id=?", "wh").await;
    assert_eq!(failures, Some(1));
    let backoff = scalar(
        &app,
        "SELECT next_attempt_at FROM webhooks WHERE id=?",
        "wh",
    )
    .await;
    assert!(backoff.unwrap() > payroof::time::now());

    // Still backing off: nothing is attempted.
    delivery::tick(&app).await.unwrap();
    assert_eq!(seen(&receiver), ["evt_1"]);

    // Once due, the head is retried first and the rest follow in the order they were queued.
    make_due(&app, "wh").await;
    delivery::tick(&app).await.unwrap();
    assert_eq!(
        seen(&receiver),
        ["evt_1", "evt_1", "evt_2", "evt_3", "evt_4"]
    );
    assert_eq!(
        scalar(&app, "SELECT failures FROM webhooks WHERE id=?", "wh").await,
        Some(0),
        "a success ends the back-off"
    );
    // Drained: the receiver is idle until something is queued.
    delivery::tick(&app).await.unwrap();
    assert_eq!(
        scalar(
            &app,
            "SELECT next_attempt_at FROM webhooks WHERE id=?",
            "wh"
        )
        .await,
        None
    );
    assert_eq!(seen(&receiver).len(), 5);
}

#[tokio::test]
async fn a_delivery_that_is_given_up_no_longer_blocks_the_ones_behind_it() {
    let app = app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    queue(&app, "wh", "tr_1", "seen", "evt_1").await;
    queue(&app, "wh", "tr_1", "confirmed", "evt_2").await;
    receiver
        .lock()
        .unwrap()
        .failing
        .insert("evt_1".into(), u32::MAX);
    // One attempt short of the limit.
    sqlx::query("UPDATE webhook_deliveries SET attempts=? WHERE event_id='evt_1'")
        .bind(delivery::MAX_ATTEMPTS - 1)
        .execute(&app.db)
        .await
        .unwrap();

    delivery::tick(&app).await.unwrap();
    assert_eq!(seen(&receiver), ["evt_1"]);
    let given_up: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM webhook_deliveries WHERE event_id='evt_1' AND failed_at IS NOT NULL AND attempts=?",
    )
    .bind(delivery::MAX_ATTEMPTS)
    .fetch_one(&app.db)
    .await
    .unwrap();
    assert_eq!(given_up, 1);

    make_due(&app, "wh").await;
    delivery::tick(&app).await.unwrap();
    assert_eq!(
        seen(&receiver),
        ["evt_1", "evt_2"],
        "the given-up delivery is not retried; its successor goes out"
    );
}

#[tokio::test]
async fn a_dead_receiver_with_a_deep_queue_cannot_starve_the_others_and_work_per_tick_is_bounded() {
    let app = app().await;
    let (dead_url, dead) = receiver().await;
    let (live_url, live) = receiver().await;
    webhook(&app, "wh_dead", &dead_url).await;
    webhook(&app, "wh_live", &live_url).await;
    // The dead receiver's queue is older and far deeper than a tick can serve.
    let mut tx = payroof::db::write(&app.db).await.unwrap();
    for n in 0..2000 {
        let id = format!("evt_dead_{n}");
        sqlx::query("INSERT INTO transfer_events(id,transfer_id,event,payload_json,created_at) VALUES(?,?,'seen','{}',0)")
            .bind(&id)
            .bind(format!("tr_{n}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at) VALUES('wh_dead',?,?,'seen',0)")
            .bind(&id)
            .bind(format!("tr_{n}"))
            .execute(&mut *tx)
            .await
            .unwrap();
        dead.lock().unwrap().failing.insert(id, u32::MAX);
    }
    tx.commit().await.unwrap();
    sqlx::query("UPDATE webhooks SET next_attempt_at=0 WHERE id='wh_dead'")
        .execute(&app.db)
        .await
        .unwrap();
    for n in 0..25 {
        queue(&app, "wh_live", "tr_live", "seen", &format!("evt_live_{n}")).await;
    }

    delivery::tick(&app).await.unwrap();
    assert_eq!(
        dead.lock().unwrap().seen.len(),
        1,
        "one attempt, then back-off"
    );
    assert_eq!(
        seen(&live).len(),
        10,
        "a receiver gets a bounded share per tick"
    );
    delivery::tick(&app).await.unwrap();
    delivery::tick(&app).await.unwrap();
    assert_eq!(seen(&live).len(), 25);
    assert_eq!(
        dead.lock().unwrap().seen.len(),
        1,
        "the dead receiver is still backing off"
    );
    // Delivered in queue order.
    let expected: Vec<String> = (0..25).map(|n| format!("evt_live_{n}")).collect();
    assert_eq!(seen(&live), expected);
    delivery::tick(&app).await.unwrap();
    assert_eq!(
        scalar(
            &app,
            "SELECT next_attempt_at FROM webhooks WHERE id=?",
            "wh_live"
        )
        .await,
        None
    );
}
