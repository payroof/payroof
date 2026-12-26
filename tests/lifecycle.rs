//! The life of an address: `PUT`, expiry, deletion, permanence, and the limits on unpaid ones.
mod common;
use axum::http::StatusCode;
use common::*;
use payroof::{maintenance::lifecycle, time::now};
use serde_json::json;

/// An app with one `bip32` project and a node for each given chain.
async fn scanned(chains: &[&str]) -> (payroof::App, String, Vec<Node>) {
    let mut nodes = Vec::new();
    let mut configured = Vec::new();
    for id in chains {
        let node = Node::start(id.rsplit(':').next().unwrap().parse().unwrap()).await;
        configured.push(chain(id, &node.url));
        nodes.push(node);
    }
    let mut settings = settings();
    settings["chains"] = json!(configured);
    let app = app(settings).await;
    let token = bip32(&app, "shop", 1).await;
    (app, token, nodes)
}

/// Moves a record's watch time to `seconds` from now.
async fn watch_until(app: &payroof::App, reference: &str, seconds: i64) -> i64 {
    let until = now() + seconds;
    sqlx::query("UPDATE addresses SET watch_until=? WHERE reference=?")
        .bind(until)
        .bind(reference)
        .execute(&app.db)
        .await
        .unwrap();
    until
}

async fn records(app: &payroof::App) -> i64 {
    number(app, "SELECT COUNT(*) FROM addresses").await
}

/// Expires and deletes what can be.
async fn clean(app: &payroof::App) -> u64 {
    lifecycle::expire(app).await.unwrap();
    lifecycle::delete_expired(app).await.unwrap()
}

#[tokio::test]
async fn repeated_and_parallel_puts_return_one_record() {
    let db = Database::new();
    let app = open(settings(), Some(&db.0)).await.unwrap();
    ready(&app).await;
    let token = bip32(&app, "shop", 1).await;
    let calls = (0..16).map(|_| put(&app, "shop", &token, "ORDER-1"));
    let answers = futures_util::future::join_all(calls).await;
    let created = answers
        .iter()
        .filter(|a| a.0 == StatusCode::CREATED)
        .count();
    assert_eq!(created, 1);
    for (status, body) in &answers {
        assert!(status.is_success());
        assert_eq!(body["index"], 0);
        assert_eq!(body["destinations"], answers[0].1["destinations"]);
        assert!(body["watch_until"].is_string());
    }
    assert_eq!(records(&app).await, 1);
    assert_eq!(number(&app, "SELECT COUNT(*) FROM watched").await, 1);
    counters_match(&app).await;
    assert_eq!(put(&app, "shop", &token, "ORDER-2").await.1["index"], 1);
}

#[tokio::test]
async fn a_repeat_extends_the_watch_and_never_shortens_it() {
    let app = app(settings()).await;
    ready(&app).await;
    let token = bip32(&app, "shop", 1).await;
    put(&app, "shop", &token, "ORDER").await;
    let week = 7 * 86_400;
    let read = "SELECT watch_until FROM addresses";

    watch_until(&app, "ORDER", 60).await;
    put(&app, "shop", &token, "ORDER").await;
    assert!(number(&app, read).await >= now() + week - 5);

    let later = watch_until(&app, "ORDER", 3 * week).await;
    put(&app, "shop", &token, "ORDER").await;
    assert_eq!(number(&app, read).await, later);
}

#[tokio::test]
async fn an_expired_record_is_deleted_once_the_chain_moved_past_it_and_gets_a_new_index() {
    let (app, token, nodes) = scanned(&[CHAIN]).await;
    let node = &nodes[0];
    node.mine(now() - 100, vec![]);
    scan(&app, CHAIN).await;
    let (_, first) = put(&app, "shop", &token, "ORDER").await;
    let until = watch_until(&app, "ORDER", -50).await;

    assert_eq!(lifecycle::expire(&app).await.unwrap(), 1);
    counters_match(&app).await;
    // Watched without gaps until deleted, and no block past the deadline is final yet.
    assert_eq!(lifecycle::delete_expired(&app).await.unwrap(), 0);
    // A block after the deadline that is not `confirmations` deep does not allow it.
    node.mine(until + 10, vec![]);
    scan(&app, CHAIN).await;
    assert_eq!(lifecycle::delete_expired(&app).await.unwrap(), 0);
    node.mine(until + 20, vec![]);
    scan(&app, CHAIN).await;
    assert_eq!(lifecycle::delete_expired(&app).await.unwrap(), 1);
    assert_eq!(records(&app).await, 0);
    assert_eq!(number(&app, "SELECT COUNT(*) FROM watched").await, 0);
    counters_match(&app).await;

    let (status, again) = put(&app, "shop", &token, "ORDER").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(again["index"], 1);
    assert_ne!(again["destinations"], first["destinations"]);
    // A payment to the deleted address reports nothing.
    node.mine(now(), vec![native(9, &destination(&first, CHAIN), 5000)]);
    scan(&app, CHAIN).await;
    assert_eq!(number(&app, "SELECT COUNT(*) FROM transfers").await, 0);
}

#[tokio::test]
async fn a_put_takes_an_expired_record_back() {
    let app = app(settings()).await;
    ready(&app).await;
    let token = bip32(&app, "shop", 1).await;
    put(&app, "shop", &token, "ORDER").await;
    watch_until(&app, "ORDER", -1).await;
    lifecycle::expire(&app).await.unwrap();
    assert_eq!(number(&app, "SELECT unpaid FROM projects").await, 0);
    let (status, body) = put(&app, "shop", &token, "ORDER").await;
    assert_eq!((status, body["index"].as_i64()), (StatusCode::OK, Some(0)));
    assert_eq!(number(&app, "SELECT unpaid FROM projects").await, 1);
    counters_match(&app).await;
}

#[tokio::test]
async fn one_lagging_or_stopped_chain_holds_every_deletion_back() {
    let (app, token, nodes) = scanned(&[CHAIN, OTHER_CHAIN]).await;
    nodes[0].mine(now() - 100, vec![]);
    nodes[1].mine(now() - 100, vec![]);
    scan(&app, CHAIN).await;
    scan(&app, OTHER_CHAIN).await;
    put(&app, "shop", &token, "ORDER").await;
    let until = watch_until(&app, "ORDER", -50).await;
    for time in [until + 10, until + 20] {
        nodes[0].mine(time, vec![]);
    }
    scan(&app, CHAIN).await;
    // The other chain stopped before the deadline.
    assert_eq!(clean(&app).await, 0);
    let mut connection = app.db.acquire().await.unwrap();
    let horizon = lifecycle::horizon(&mut connection, &app.config)
        .await
        .unwrap();
    drop(connection);
    assert_eq!(horizon.chain, OTHER_CHAIN);
    // A lagging scanner: its final block is still before the deadline.
    nodes[1].mine(until - 10, vec![]);
    nodes[1].mine(until - 5, vec![]);
    scan(&app, OTHER_CHAIN).await;
    assert_eq!(clean(&app).await, 0);
    nodes[1].mine(until + 1, vec![]);
    nodes[1].mine(until + 2, vec![]);
    scan(&app, OTHER_CHAIN).await;
    assert_eq!(clean(&app).await, 1);
}

#[tokio::test]
async fn a_confirmed_payment_keeps_the_address_and_smaller_ones_do_not() {
    let (app, token, nodes) = scanned(&[CHAIN]).await;
    let node = &nodes[0];
    node.mine(now() - 100, vec![]);
    scan(&app, CHAIN).await;
    let (_, paid) = put(&app, "shop", &token, "PAID").await;
    let (_, small) = put(&app, "shop", &token, "SMALL").await;
    node.mine(
        now() - 90,
        vec![
            native(1, &destination(&paid, CHAIN), MINIMUM),
            token_payment(2, &destination(&small, CHAIN)),
        ],
    );
    node.mine(now() - 80, vec![]);
    scan(&app, CHAIN).await;
    counters_match(&app).await;
    assert_eq!(number(&app, "SELECT permanent FROM projects").await, 1);
    assert_eq!(number(&app, "SELECT COUNT(*) FROM paid_addresses").await, 1);
    let (status, body) = put(&app, "shop", &token, "PAID").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["watch_until"].is_null(), "{body}");

    // Long after the deadline only the permanent record is left.
    watch_until(&app, "SMALL", -1).await;
    node.mine(now() + 10, vec![]);
    node.mine(now() + 20, vec![]);
    scan(&app, CHAIN).await;
    lifecycle::expire(&app).await.unwrap();
    // The transfer row of the small payment still blocks its record.
    assert_eq!(lifecycle::delete_expired(&app).await.unwrap(), 0);
    run(&app, "UPDATE chain_state SET next_height=next_height+2000").await;
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 2);
    assert_eq!(lifecycle::delete_expired(&app).await.unwrap(), 1);
    assert_eq!(records(&app).await, 1);
    counters_match(&app).await;

    // The permanent address is watched for good: a later payment is reported and listed once.
    run(&app, "UPDATE chain_state SET next_height=next_height-2000").await;
    node.mine(
        now() + 30,
        vec![native(3, &destination(&paid, CHAIN), MINIMUM)],
    );
    node.mine(now() + 40, vec![]);
    scan(&app, CHAIN).await;
    assert_eq!(number(&app, "SELECT COUNT(*) FROM transfers").await, 1);
    assert_eq!(number(&app, "SELECT COUNT(*) FROM paid_addresses").await, 1);
}

fn token_payment(tx: u64, to: &str) -> Payment {
    common::token(tx, to, MINIMUM - 1, 0)
}

async fn limited(addresses: serde_json::Value, projects: serde_json::Value) -> payroof::App {
    let mut settings = settings();
    settings["addresses"] = addresses;
    settings["projects"] = projects;
    // `[projects]` is checked against the database: the ids are added after startup.
    let config = parse(settings);
    let db = pool(None).await;
    let mut bare = config.clone();
    bare.projects.clear();
    payroof::startup::prepare(&db, &bare).await.unwrap();
    let app = std::sync::Arc::new(state(db, config));
    ready(&app).await;
    app
}

async fn status(app: &payroof::App, token: &str, reference: &str) -> (StatusCode, String) {
    let project = if token.is_empty() { "" } else { "shop" };
    let (status, body) = put(app, project, token, reference).await;
    (
        status,
        body["error"].as_str().unwrap_or_default().to_owned(),
    )
}

#[tokio::test]
async fn the_quota_grows_with_permanent_addresses_and_expired_ones_free_it() {
    let app = limited(json!({"project_unpaid":2,"per_permanent":3}), json!({})).await;
    let token = bip32(&app, "shop", 1).await;
    assert!(status(&app, &token, "A").await.0.is_success());
    assert!(status(&app, &token, "B").await.0.is_success());
    let refused = (StatusCode::CONFLICT, "address_quota_exceeded".to_owned());
    assert_eq!(status(&app, &token, "C").await, refused);
    // Repeats keep working.
    assert_eq!(status(&app, &token, "A").await.0, StatusCode::OK);

    watch_until(&app, "A", -1).await;
    lifecycle::expire(&app).await.unwrap();
    assert!(status(&app, &token, "C").await.0.is_success());
    // Taken back above the quota: it was counted before.
    assert_eq!(status(&app, &token, "A").await.0, StatusCode::OK);
    assert_eq!(status(&app, &token, "D").await, refused);
    let (_, view) = get(&app, "/v1/projects/shop", &token).await;
    assert_eq!(view["quota"], json!({"unpaid":3,"limit":2,"permanent":0}));

    let mut connection = app.db.acquire().await.unwrap();
    payroof::records::keep(&mut connection, 1, 1).await.unwrap();
    drop(connection);
    assert!(status(&app, &token, "D").await.0.is_success());
    let (_, view) = get(&app, "/v1/projects/shop", &token).await;
    assert_eq!(view["quota"], json!({"unpaid":3,"limit":5,"permanent":1}));
    counters_match(&app).await;
}

#[tokio::test]
async fn an_explicit_quota_replaces_the_computed_one() {
    let app = limited(
        json!({"project_unpaid":1}),
        json!({"prj_1":{"unpaid_quota":2}}),
    )
    .await;
    let token = bip32(&app, "shop", 1).await;
    assert!(status(&app, &token, "A").await.0.is_success());
    assert!(status(&app, &token, "B").await.0.is_success());
    assert_eq!(status(&app, &token, "C").await.1, "address_quota_exceeded");
}

#[tokio::test]
async fn the_server_reserve_is_kept_for_proven_and_trusted_projects_and_counts_expired_rows() {
    let app = limited(
        json!({"server_unpaid":5,"reserved_percent":40,"reserved_after_permanent":1}),
        json!({"prj_2":{"trusted":true}}),
    )
    .await;
    let untrusted = bip32(&app, "shop", 1).await;
    let trusted = bip32(&app, "other", 2).await;
    for reference in ["A", "B", "C"] {
        assert!(status(&app, &untrusted, reference).await.0.is_success());
    }
    let full = (
        StatusCode::SERVICE_UNAVAILABLE,
        "address_capacity".to_owned(),
    );
    assert_eq!(status(&app, &untrusted, "D").await, full);
    // Expired rows free the project's quota but still occupy the server.
    watch_until(&app, "A", -1).await;
    lifecycle::expire(&app).await.unwrap();
    assert_eq!(status(&app, &untrusted, "D").await, full);
    assert_eq!(
        put(&app, "other", &trusted, "A").await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        put(&app, "other", &trusted, "B").await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        put(&app, "other", &trusted, "C").await.1["error"],
        "address_capacity",
        "the whole server is full"
    );
    // Permanent addresses no longer count as unpaid, and prove the project.
    let mut connection = app.db.acquire().await.unwrap();
    payroof::records::keep(&mut connection, 2, 1).await.unwrap();
    drop(connection);
    assert!(status(&app, &untrusted, "D").await.0.is_success());
    counters_match(&app).await;
}

#[tokio::test]
async fn new_addresses_are_rate_limited_over_all_projects_and_repeats_are_not() {
    let mut settings = settings();
    settings["limits"]["server_allocations_per_minute"] = json!(2);
    let app = app(settings).await;
    ready(&app).await;
    let a = bip32(&app, "shop", 1).await;
    let b = bip32(&app, "other", 2).await;
    assert!(put(&app, "shop", &a, "A").await.0.is_success());
    assert!(put(&app, "other", &b, "A").await.0.is_success());
    let (status, body) = put(&app, "shop", &a, "B").await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    assert_eq!(put(&app, "shop", &a, "A").await.0, StatusCode::OK);
}

#[tokio::test]
async fn low_disk_space_stops_new_addresses_and_projects_but_not_repeats() {
    let db = Database::new();
    let mut settings = settings();
    settings["database"] = json!(format!("sqlite://{}", db.0.display()));
    let app = open(settings.clone(), Some(&db.0)).await.unwrap();
    ready(&app).await;
    let token = bip32(&app, "shop", 1).await;
    assert!(put(&app, "shop", &token, "A").await.0.is_success());

    settings["addresses"] = json!({"min_free_bytes": u64::MAX});
    let full = std::sync::Arc::new(state(app.db.clone(), parse(settings)));
    let (status, body) = put(&full, "shop", &token, "B").await;
    assert_eq!(status, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(body["error"], "storage_low");
    assert_eq!(put(&full, "shop", &token, "A").await.0, StatusCode::OK);
    assert_eq!(records(&full).await, 1);
}

#[tokio::test]
async fn nothing_is_offered_before_a_start_height_is_saved() {
    let app = app(settings()).await;
    let token = bip32(&app, "shop", 1).await;
    let (status, body) = put(&app, "shop", &token, "A").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "chains_not_ready");
    assert_eq!(records(&app).await, 0);
}

#[tokio::test]
async fn exhausted_indexes_are_refused() {
    let app = app(settings()).await;
    ready(&app).await;
    let token = bip32(&app, "shop", 1).await;
    run(&app, "UPDATE projects SET next_address_index=2147483648").await;
    let (status, body) = put(&app, "shop", &token, "A").await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"], "derivation_exhausted");
}
