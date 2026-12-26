//! A full disk: the scanner, `PUT` and delivery change nothing they cannot finish, and carry on
//! once there is room again.
mod common;
use axum::{Router, http::StatusCode, routing::post};
use common::*;
use payroof::{App, delivery, time::now};
use serde_json::json;

/// Allows the database no page beyond those it has. The app must hold one connection.
async fn fill_up(app: &App) {
    let pages = number(app, "PRAGMA page_count").await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "PRAGMA max_page_count={pages}"
    )))
    .execute(&app.db)
    .await
    .unwrap();
}

async fn make_room(app: &App) {
    run(app, "PRAGMA max_page_count=1000000").await;
}

/// An app in memory (one connection) with a project and a node.
async fn scanned() -> (App, String, Node) {
    let node = Node::start(31337).await;
    let mut settings = settings();
    settings["chains"] = json!([chain(CHAIN, &node.url)]);
    let app = app(settings).await;
    let token = bip32(&app, "shop", 1).await;
    node.mine(now(), vec![]);
    scan(&app, CHAIN).await;
    (app, token, node)
}

#[tokio::test]
async fn a_put_without_room_is_refused_whole_and_works_later() {
    let (app, token, _node) = scanned().await;
    fill_up(&app).await;
    // The free space of the pages already there is used up first.
    let mut refused = None;
    for n in 0..1000 {
        let reference = format!("{n:0>100}");
        let (status, body) = put(&app, "shop", &token, &reference).await;
        if status != StatusCode::CREATED {
            refused = Some((reference, status, body));
            break;
        }
    }
    let (reference, status, body) = refused.expect("the database never filled up");
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE, "{body}");
    assert_eq!(body["error"], "storage_full");
    let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM addresses WHERE reference=?")
        .bind(&reference)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(stored, 0);
    counters_match(&app).await;
    assert_eq!(
        number(&app, "SELECT COUNT(*) FROM watched").await,
        number(&app, "SELECT COUNT(*) FROM addresses").await
    );
    make_room(&app).await;
    assert_eq!(
        put(&app, "shop", &token, &reference).await.0,
        StatusCode::CREATED
    );
    counters_match(&app).await;
}

#[tokio::test]
async fn the_scanner_keeps_its_place_without_room_and_continues_later() {
    let (app, token, node) = scanned().await;
    let mut payments = Vec::new();
    for n in 0..200 {
        let (_, allocated) = put(&app, "shop", &token, &format!("ORDER-{n}")).await;
        payments.push(native(n + 1, &destination(&allocated, CHAIN), MINIMUM));
    }
    node.mine(now(), payments);
    node.mine(now(), vec![]);
    let next = number(&app, "SELECT next_height FROM chain_state").await;
    fill_up(&app).await;
    let config = &app.config.chains[0];
    let rpc = payroof::scanner::rpc::Rpc::new(config).unwrap();
    let mut state = payroof::scanner::ScanState::default();
    let error = payroof::scanner::scan(&app, config, &rpc, &mut state, 100)
        .await
        .err()
        .expect("200 transfers fit into a full database");
    assert!(error.to_string().contains("full"), "{error:#}");
    assert_eq!(
        number(&app, "SELECT next_height FROM chain_state").await,
        next
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM transfers").await, 0);
    counters_match(&app).await;
    make_room(&app).await;
    scan(&app, CHAIN).await;
    assert_eq!(number(&app, "SELECT COUNT(*) FROM transfers").await, 200);
    assert_eq!(
        number(&app, "SELECT COUNT(*) FROM paid_addresses").await,
        200
    );
    counters_match(&app).await;
}

#[tokio::test]
async fn a_delivery_that_cannot_be_recorded_is_retried_after_its_back_off() {
    let (app, token, node) = scanned().await;
    let received = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = received.clone();
    let receiver = Router::new().route(
        "/",
        post(move || {
            let counter = counter.clone();
            async move {
                counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                StatusCode::NO_CONTENT
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, receiver).await.unwrap() });
    let (status, _) = send(
        &app,
        "POST",
        "/v1/projects/shop/webhooks",
        &token,
        Some(json!({"url":url,"events":["seen"]})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, allocated) = put(&app, "shop", &token, "ORDER-1").await;
    node.mine(
        now(),
        vec![native(1, &destination(&allocated, CHAIN), MINIMUM)],
    );
    scan(&app, CHAIN).await;
    // Writing that it was sent needs more room than there is; what precedes the request does not.
    run(&app, "CREATE TABLE ballast(data BLOB)").await;
    run(
        &app,
        "CREATE TRIGGER heavy AFTER UPDATE OF sent_at ON webhook_deliveries
         BEGIN INSERT INTO ballast VALUES(zeroblob(1048576)); END",
    )
    .await;
    fill_up(&app).await;
    assert!(delivery::tick(&app).await.is_err());
    assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        number(
            &app,
            "SELECT COUNT(*) FROM webhook_deliveries WHERE sent_at IS NULL AND attempts=1"
        )
        .await,
        1
    );
    // Not sent again at once: the back-off was written before the request.
    delivery::tick(&app).await.unwrap();
    assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), 1);
    make_room(&app).await;
    run(&app, "UPDATE webhook_deliveries SET next_attempt_at=0").await;
    run(
        &app,
        "UPDATE webhooks SET next_attempt_at=0,paused_until=NULL",
    )
    .await;
    delivery::tick(&app).await.unwrap();
    assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(
        number(
            &app,
            "SELECT COUNT(*) FROM webhook_deliveries WHERE sent_at IS NOT NULL"
        )
        .await,
        1
    );
}
