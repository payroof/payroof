//! Webhook delivery: order within a transfer, pauses and probes, expiry and bounded work.
mod common;
use common::*;
use payroof::{App, delivery};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone, Copy)]
enum Reply {
    Status(u16),
    /// No answer before the attempt times out.
    Hang,
}

#[derive(Default)]
struct Receiver {
    /// (`payroof-id`, body, signature) in arrival order.
    seen: Vec<(String, String, String)>,
    /// How an event is answered; an event not listed is accepted.
    replies: BTreeMap<String, Reply>,
    /// Answers every event while set.
    down: Option<u16>,
}
type Shared = Arc<Mutex<Receiver>>;

async fn receiver() -> (String, Shared) {
    let state: Shared = Arc::default();
    let shared = state.clone();
    let router = axum::Router::new().fallback(move |h: axum::http::HeaderMap, body: String| {
        let shared = shared.clone();
        async move {
            let header = |name: &str| h[name].to_str().unwrap().to_string();
            let reply = {
                let mut receiver = shared.lock().unwrap();
                let id = header("payroof-id");
                receiver
                    .seen
                    .push((id.clone(), body, header("payroof-signature")));
                match receiver.down {
                    Some(status) => Reply::Status(status),
                    None => *receiver.replies.get(&id).unwrap_or(&Reply::Status(204)),
                }
            };
            match reply {
                Reply::Status(status) => axum::http::StatusCode::from_u16(status).unwrap(),
                Reply::Hang => std::future::pending().await,
            }
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, state)
}

fn ids(receiver: &Shared) -> Vec<String> {
    let seen = &receiver.lock().unwrap().seen;
    seen.iter().map(|s| s.0.clone()).collect()
}

async fn delivery_app() -> App {
    let mut app = app(settings()).await;
    Arc::get_mut(&mut app).unwrap().attempt_timeout = Duration::from_millis(300);
    // Only the delivery tables matter here, not full transfers.
    run(&app, "PRAGMA foreign_keys=OFF").await;
    app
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

/// Queues an event of `transfer` as the scanner does, for every webhook.
async fn queue(app: &App, transfer: &str, event: &str, event_id: &str) {
    let mut tx = payroof::db::write(&app.db).await.unwrap();
    sqlx::query("INSERT INTO transfer_events(id,transfer_id,event,payload_json,created_at) VALUES(?,?,?,?,unixepoch())")
        .bind(event_id)
        .bind(transfer)
        .bind(event)
        .bind(format!("{{\"id\":\"{event_id}\"}}"))
        .execute(&mut *tx)
        .await
        .unwrap();
    match event {
        "orphaned" => delivery::queue::retract(&mut tx, transfer, event_id).await,
        _ => delivery::queue::enqueue(&mut tx, 1, transfer, event_id, event).await,
    }
    .unwrap();
    tx.commit().await.unwrap();
}

/// Time passes: every stored delivery timestamp moves back.
async fn advance(app: &App, seconds: i64) {
    for sql in [
        "UPDATE webhooks SET next_attempt_at=next_attempt_at-?1,paused_until=paused_until-?1",
        "UPDATE webhook_deliveries SET next_attempt_at=next_attempt_at-?1,created_at=created_at-?1",
    ] {
        sqlx::query(sql)
            .bind(seconds)
            .execute(&app.db)
            .await
            .unwrap();
    }
}

async fn tick(app: &App) {
    delivery::tick(app).await.unwrap();
}

const UNFINISHED: &str =
    "SELECT COUNT(*) FROM webhook_deliveries WHERE sent_at IS NULL AND failed_at IS NULL";

#[tokio::test]
async fn a_refused_event_holds_back_only_the_later_events_of_its_transfer() {
    let app = delivery_app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    receiver
        .lock()
        .unwrap()
        .replies
        .insert("evt_1".into(), Reply::Status(500));
    queue(&app, "tr_1", "seen", "evt_1").await;
    queue(&app, "tr_1", "confirmed", "evt_2").await;
    queue(&app, "tr_2", "seen", "evt_3").await;
    tick(&app).await;
    assert_eq!(ids(&receiver), ["evt_1", "evt_3"]);
    assert_eq!(number(&app, "SELECT failures FROM webhooks").await, 0);
    tick(&app).await;
    assert_eq!(ids(&receiver).len(), 2, "backing off");

    receiver.lock().unwrap().replies.clear();
    advance(&app, 11).await;
    tick(&app).await;
    assert_eq!(ids(&receiver), ["evt_1", "evt_3", "evt_1", "evt_2"]);
    let seen = receiver.lock().unwrap().seen.clone();
    assert_eq!(
        (&seen[0].0, &seen[0].1),
        (&seen[2].0, &seen[2].1),
        "same id and body"
    );
    assert_eq!(number(&app, UNFINISHED).await, 0);
    assert_eq!(
        number(
            &app,
            "SELECT COUNT(*) FROM webhooks WHERE next_attempt_at IS NOT NULL"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn an_event_that_times_out_cannot_starve_the_others() {
    let app = delivery_app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    receiver
        .lock()
        .unwrap()
        .replies
        .insert("poison".into(), Reply::Hang);
    queue(&app, "tr_p", "seen", "poison").await;
    for n in 0..3 {
        queue(&app, &format!("tr_{n}"), "seen", &format!("evt_{n}")).await;
    }
    tick(&app).await;
    assert_eq!(ids(&receiver), ["poison"]);
    assert_eq!(number(&app, "SELECT failures FROM webhooks").await, 1);
    tick(&app).await;
    assert_eq!(ids(&receiver).len(), 1, "paused");
    // After the pause the others are probed, and the first success resumes the queue.
    advance(&app, 10).await;
    run(&app, "UPDATE webhook_deliveries SET next_attempt_at=next_attempt_at+3600 WHERE event_id='poison'").await;
    tick(&app).await;
    assert_eq!(ids(&receiver), ["poison", "evt_0", "evt_1", "evt_2"]);
    assert_eq!(number(&app, "SELECT failures FROM webhooks").await, 0);
}

#[tokio::test]
async fn delivery_resumes_after_days_of_outage() {
    let app = delivery_app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    receiver.lock().unwrap().down = Some(503);
    for n in 0..5 {
        queue(&app, &format!("tr_{n}"), "seen", &format!("evt_{n}")).await;
    }
    // Far more attempts than any cap: one per probe, the pause growing to one hour.
    for _ in 0..40 {
        tick(&app).await;
        let now = payroof::time::now();
        let paused = number(&app, "SELECT paused_until FROM webhooks").await;
        assert!(paused > now && paused <= now + 3600);
        advance(&app, 3601).await;
    }
    assert_eq!(ids(&receiver).len(), 40);
    assert_eq!(
        number(&app, UNFINISHED).await,
        5,
        "nothing is given up by attempts"
    );
    let longest = "SELECT MAX(next_attempt_at) FROM webhook_deliveries";
    assert!(number(&app, longest).await <= payroof::time::now() + 3600);
    // The probes visited every event, not only the first.
    assert_eq!(
        ids(&receiver)
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        5
    );
    receiver.lock().unwrap().down = None;
    tick(&app).await;
    tick(&app).await;
    assert_eq!(
        number(&app, UNFINISHED).await,
        0,
        "held-back events become due at once"
    );
    assert_eq!(number(&app, "SELECT failures FROM webhooks").await, 0);
}

#[tokio::test]
async fn a_lost_answer_is_followed_by_orphaned_and_an_unsent_one_is_not() {
    let app = delivery_app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    receiver
        .lock()
        .unwrap()
        .replies
        .insert("evt_1".into(), Reply::Hang);
    queue(&app, "tr_1", "seen", "evt_1").await;
    tick(&app).await;
    // The attempt is on record although no answer came.
    assert_eq!(
        number(&app, "SELECT attempts FROM webhook_deliveries").await,
        1
    );
    // It expires, and another `seen` expires without ever being attempted.
    queue(&app, "tr_2", "seen", "evt_2").await;
    advance(&app, 14 * 86_400).await;
    assert_eq!(delivery::queue::expire(&app).await.unwrap(), 2);
    queue(&app, "tr_1", "orphaned", "evt_3").await;
    queue(&app, "tr_2", "orphaned", "evt_4").await;
    run(
        &app,
        "UPDATE webhooks SET paused_until=NULL,next_attempt_at=0",
    )
    .await;
    receiver.lock().unwrap().replies.clear();
    tick(&app).await;
    assert_eq!(ids(&receiver), ["evt_1", "evt_3"]);
}

#[tokio::test]
async fn an_event_expires_fourteen_days_after_it_happened_and_frees_its_successor() {
    let app = delivery_app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    receiver
        .lock()
        .unwrap()
        .replies
        .insert("evt_1".into(), Reply::Status(404));
    queue(&app, "tr_1", "seen", "evt_1").await;
    tick(&app).await;
    advance(&app, 13 * 86_400).await;
    queue(&app, "tr_1", "confirmed", "evt_2").await;
    assert_eq!(delivery::queue::expire(&app).await.unwrap(), 0);
    advance(&app, 86_400 + 1).await;
    // The worker itself gives up what is too old, without another attempt.
    tick(&app).await;
    assert_eq!(ids(&receiver), ["evt_1", "evt_2"]);
    assert_eq!(
        number(
            &app,
            "SELECT COUNT(*) FROM webhook_deliveries WHERE failed_at IS NOT NULL"
        )
        .await,
        1
    );
}

#[tokio::test]
async fn a_dead_receiver_cannot_starve_others_and_a_tick_is_bounded() {
    let app = delivery_app().await;
    let (dead_url, dead) = receiver().await;
    let (live_url, live) = receiver().await;
    dead.lock().unwrap().down = Some(502);
    webhook(&app, "wh_dead", &dead_url).await;
    webhook(&app, "wh_live", &live_url).await;
    for n in 0..200 {
        queue(&app, &format!("tr_{n}"), "seen", &format!("evt_{n}")).await;
    }
    tick(&app).await;
    assert_eq!(ids(&dead).len(), 1, "one attempt, then paused");
    assert_eq!(
        ids(&live).len(),
        10,
        "a receiver gets a bounded share per tick"
    );
    tick(&app).await;
    assert_eq!(ids(&live).len(), 20);
    assert_eq!(ids(&dead).len(), 1);
}

#[tokio::test]
async fn a_corrupt_delivery_fails_alone() {
    let app = delivery_app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    queue(&app, "tr_1", "seen", "evt_1").await;
    queue(&app, "tr_2", "seen", "evt_2").await;
    run(
        &app,
        "UPDATE transfer_events SET payload_json='not json' WHERE id='evt_1'",
    )
    .await;
    tick(&app).await;
    assert_eq!(ids(&receiver), ["evt_2"]);
    assert_eq!(
        number(
            &app,
            "SELECT COUNT(*) FROM webhook_deliveries WHERE failed_at IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(number(&app, UNFINISHED).await, 0);
}

const RELAY_TOKEN: [u8; 32] = [7; 32];
/// A running `payroof relay` that may reach this machine, and its URL.
async fn relay() -> String {
    let router = delivery::relay::router(zeroize::Zeroizing::new(RELAY_TOKEN), true);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}
fn send_through(app: &mut App, url: &str, token: &[u8; 32]) {
    Arc::get_mut(app).unwrap().relay = Some(delivery::relay::Relay::new(url, token).unwrap());
}

#[tokio::test]
async fn a_relay_carries_the_signed_event_and_the_receivers_answer() {
    let mut app = delivery_app().await;
    let (url, receiver) = receiver().await;
    send_through(&mut app, &relay().await, &RELAY_TOKEN);
    webhook(&app, "wh", &url).await;
    receiver
        .lock()
        .unwrap()
        .replies
        .insert("evt_1".into(), Reply::Status(400));
    queue(&app, "tr_1", "seen", "evt_1").await;
    queue(&app, "tr_2", "seen", "evt_2").await;
    tick(&app).await;
    assert_eq!(ids(&receiver), ["evt_1", "evt_2"]);
    let seen = receiver.lock().unwrap().seen.clone();
    assert_eq!(seen[1].1, "{\"id\":\"evt_2\"}");
    assert!(seen[1].2.starts_with("v1="));
    // The refusal is the receiver's own, so only that event waits.
    let status = "SELECT last_status FROM webhook_deliveries WHERE event_id='evt_1'";
    assert_eq!(number(&app, status).await, 400);
    assert_eq!(number(&app, UNFINISHED).await, 1);
    assert_eq!(number(&app, "SELECT failures FROM webhooks").await, 0);
}

#[tokio::test]
async fn an_event_is_never_sent_directly_when_the_relay_fails() {
    let mut app = delivery_app().await;
    let (url, receiver) = receiver().await;
    webhook(&app, "wh", &url).await;
    queue(&app, "tr_1", "seen", "evt_1").await;
    let relay = relay().await;
    for (relay, token) in [("http://127.0.0.1:1", RELAY_TOKEN), (&*relay, [8; 32])] {
        send_through(&mut app, relay, &token);
        tick(&app).await;
        assert!(ids(&receiver).is_empty());
        assert_eq!(number(&app, UNFINISHED).await, 1);
        advance(&app, 3601).await;
    }
    // Once the relay works again the event arrives.
    send_through(&mut app, &relay, &RELAY_TOKEN);
    tick(&app).await;
    assert_eq!(ids(&receiver), ["evt_1"]);
    assert_eq!(number(&app, UNFINISHED).await, 0);
}

#[tokio::test]
async fn a_relay_serves_only_its_token_and_only_public_receivers() {
    let (url, receiver) = receiver().await;
    let open = relay().await;
    let client = reqwest::Client::new();
    let token = hex::encode(RELAY_TOKEN);
    let envelope = serde_json::json!({"url":url,"headers":{"payroof-id":"evt_1"},"body":""});
    let send = |relay: &str, token: &str, body: String| {
        client.post(relay).bearer_auth(token).body(body).send()
    };
    for (token, body, status) in [
        ("", envelope.to_string(), 401),
        (&*"08".repeat(32), envelope.to_string(), 401),
        (&*token, "not json".into(), 400),
        (
            &*token,
            serde_json::json!({"url":url,"headers":{"bad name":"x"},"body":""}).to_string(),
            400,
        ),
        (&*token, "x".repeat(256 * 1024 + 1), 413),
    ] {
        assert_eq!(send(&open, token, body).await.unwrap().status(), status);
    }
    // As it runs in production, a receiver on its own machine is out of reach.
    let router = delivery::relay::router(zeroize::Zeroizing::new(RELAY_TOKEN), false);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let strict = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let answer = send(&strict, &token, envelope.to_string()).await.unwrap();
    assert_eq!(answer.status(), 200);
    assert_eq!(answer.text().await.unwrap(), r#"{"status":null}"#);
    assert!(ids(&receiver).is_empty());
    let probe = client.get(format!("{strict}/readyz")).send().await.unwrap();
    assert_eq!(probe.status(), 200);
}
