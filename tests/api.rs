//! The HTTP surface: registration, the project view, the address feed, access, pairing,
//! recovery, webhooks and request limits.
mod common;
use axum::{
    body::{Body, to_bytes},
    http::{Request, StatusCode},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use common::*;
use ed25519_dalek::{Signer, SigningKey};
use payroof::{
    App,
    domain::access::{ALL, Permission},
    http,
    time::now,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

async fn request(app: &App, method: &str, path: &str, token: &str) -> (StatusCode, Value) {
    send(app, method, path, token, None, None).await
}

async fn post(app: &App, path: &str, body: Value, token: &str) -> (StatusCode, Value) {
    send(app, "POST", path, token, Some(body), None).await
}

fn error(response: &(StatusCode, Value)) -> (StatusCode, &str) {
    (response.0, response.1["error"].as_str().unwrap_or_default())
}

/// A project `prj_1` named `main` on an app with the default settings.
async fn seeded() -> (App, String) {
    let app = app(settings()).await;
    ready(&app).await;
    let token = bip32(&app, "main", 1).await;
    (app, token)
}

async fn access_path(app: &App, token: &str) -> String {
    let id: String = sqlx::query_scalar("SELECT id FROM access WHERE secret_hash=?")
        .bind(payroof::security::secret::hash(token))
        .fetch_one(&app.db)
        .await
        .unwrap();
    format!("/v1/access/{id}")
}

/// Another credential of the project `prj_1`.
async fn credential(app: &App, permissions: &[Permission]) -> String {
    let id: i64 = sqlx::query_scalar("SELECT id FROM projects WHERE public_id='prj_1'")
        .fetch_one(&app.db)
        .await
        .unwrap();
    let mut tx = payroof::db::write(&app.db).await.unwrap();
    let token = http::auth::issue(&mut tx, id, "extra", permissions)
        .await
        .unwrap()
        .token;
    tx.commit().await.unwrap();
    token
}

fn challenge(app: &App, purpose: &str) -> altcha::Challenge {
    altcha::create_challenge(altcha::CreateChallengeOptions {
        algorithm: "PBKDF2/SHA-256".into(),
        cost: 5000,
        counter: Some(0),
        key_prefix_length: Some(4),
        hmac_signature_secret: Some(app.altcha_key.to_string()),
        expires_at: Some(now() + 120),
        data: Some([("purpose".to_string(), json!(purpose))].into()),
        ..Default::default()
    })
    .unwrap()
}

fn solved(app: &App, purpose: &str) -> altcha::Payload {
    let challenge = challenge(app, purpose);
    let solution = altcha::solve_challenge(altcha::SolveChallengeOptions::new(&challenge))
        .unwrap()
        .unwrap();
    altcha::Payload {
        challenge,
        solution,
    }
}

fn proof(app: &App, purpose: &str) -> Value {
    serde_json::to_value(solved(app, purpose)).unwrap()
}

fn owner(seed: u8) -> SigningKey {
    SigningKey::from_bytes(&[seed; 32])
}

fn recovery_key(seed: u8) -> String {
    URL_SAFE_NO_PAD.encode(owner(seed).verifying_key().as_bytes())
}

/// A `bip32` registration with the recovery key and xpub of `seed`.
fn registration(app: &App, seed: u8) -> Value {
    json!({"name":"main","recovery_public_key":recovery_key(seed),
           "address_source":{"type":"bip32","xpub":xpub(seed)},
           "altcha":proof(app, "project")})
}

fn deposits(app: &App, seed: u8, namespace: u8) -> Value {
    json!({"name":"main","recovery_public_key":recovery_key(seed),
           "address_source":{"type":"create2",
                      "namespace":format!("0x{}", format!("{namespace:02x}").repeat(32)),
                      "merchant":MERCHANT},
           "altcha":proof(app, "project")})
}

async fn register(app: &App, body: Value) -> (StatusCode, Value) {
    post(app, "/v1/projects", body, "").await
}

/// Settings that allow any number of registrations from one client.
fn open_house() -> Value {
    let mut settings = settings();
    settings["limits"]["project_per_minute"] = json!(1000);
    settings["limits"]["public_per_day"] = json!(1000);
    settings
}

#[tokio::test]
async fn a_registered_project_shows_how_its_addresses_are_made() {
    let app = app(open_house()).await;
    ready(&app).await;
    let (status, created) = register(&app, registration(&app, 1)).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let id = created["project"]["id"].as_str().unwrap();
    assert!(id.starts_with("prj_"));
    assert_eq!(created["project"]["name"], "main");
    let access = &created["access"];
    assert!(access["id"].as_str().unwrap().starts_with("acc_"));
    assert_eq!(access["name"], "First wallet");
    assert!(access["created_at"].as_str().unwrap().ends_with('Z'));
    assert_eq!(
        access["permissions"],
        json!(["references", "addresses", "webhooks", "access"])
    );
    let token = access["token"].as_str().unwrap();
    let (status, view) = get(&app, "/v1/project", token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(view["id"], id);
    assert_eq!(view["name"], "main");
    assert_eq!(view["next_address_index"], 0);
    // The xpub itself would tell every holder of a token all addresses.
    let serialized = bs58::decode(xpub(1)).with_check(None).into_vec().unwrap();
    let fingerprint = Sha256::digest(&serialized[13..]);
    assert_eq!(
        view["address_source"],
        json!({"type":"bip32","fingerprint":format!("sha256:{}", hex::encode(fingerprint))})
    );
    assert_eq!(
        view["quota"],
        json!({"unpaid":0,"unpaid_limit":10000,"permanent":0})
    );
    assert_eq!(
        view["chains"],
        json!([{"id":CHAIN,"name":"Test chain","confirmations":2,"assets":[
            {"id":native_asset(CHAIN),"symbol":"ETH","decimals":18,"retain_minimum":"1000"},
            {"id":format!("{CHAIN}/erc20:{TOKEN}"),"symbol":"TEST","decimals":18,
             "retain_minimum":"1000"}
        ]}])
    );
    assert!(view["created_at"].as_str().unwrap().ends_with('Z'));

    let (status, deposit) = register(&app, deposits(&app, 2, 7)).await;
    assert_eq!(status, StatusCode::CREATED, "{deposit}");
    let token = deposit["access"]["token"].as_str().unwrap();
    let (_, view) = get(&app, "/v1/project", token).await;
    assert_eq!(view["address_source"]["type"], "create2");
    assert_eq!(
        view["address_source"]["namespace"],
        format!("0x{}", "07".repeat(32))
    );
    assert_eq!(view["address_source"]["merchant"], MERCHANT);
    assert_eq!(view["address_source"]["terms"], json!([]));
}

#[tokio::test]
async fn registration_refuses_what_is_taken_or_malformed() {
    let app = app(open_house()).await;
    assert_eq!(
        register(&app, registration(&app, 1)).await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        register(&app, deposits(&app, 2, 7)).await.0,
        StatusCode::CREATED
    );
    let mut same_key = registration(&app, 1);
    same_key["name"] = json!("renamed");
    same_key["address_source"]["xpub"] = json!(xpub(9));
    let mut same_root = registration(&app, 3);
    same_root["address_source"]["xpub"] = json!(xpub(1));
    for (body, code) in [
        (same_key, "project_exists"),
        (same_root, "address_source_in_use"),
        (deposits(&app, 4, 7), "address_source_in_use"),
    ] {
        let response = register(&app, body).await;
        assert_eq!(error(&response), (StatusCode::CONFLICT, code));
        assert!(response.1.get("project").is_none());
    }
    for (field, value) in [
        ("namespace", "0x07"),
        ("merchant", "0x12"),
        ("merchant", "0x0000000000000000000000000000000000000000"),
    ] {
        let mut body = deposits(&app, 5, 8);
        body["address_source"][field] = json!(value);
        let response = register(&app, body).await;
        assert_eq!(
            error(&response),
            (StatusCode::BAD_REQUEST, "invalid_address_source"),
            "{field}={value}"
        );
        let message = response.1["message"].as_str().unwrap();
        assert!(message.starts_with(&format!("address_source.{field}: ")));
    }
    let mut truncated = registration(&app, 5);
    truncated["address_source"]["xpub"] = json!(&xpub(5)[..100]);
    assert_eq!(
        register(&app, truncated).await.1["message"],
        "address_source.xpub: not Base58Check"
    );
    // The fields must be the ones of the type, and the message says which is wrong.
    let mut both = registration(&app, 5);
    both["address_source"]["merchant"] = json!(MERCHANT);
    let mut neither = registration(&app, 5);
    neither["address_source"]
        .as_object_mut()
        .unwrap()
        .remove("xpub");
    let mut unknown = registration(&app, 5);
    unknown["address_source"]["type"] = json!("tron");
    for (body, reason) in [
        (both, "unknown field `merchant`"),
        (neither, "missing field `xpub`"),
        (unknown, "unknown variant `tron`"),
    ] {
        let response = register(&app, body).await;
        assert_eq!(error(&response), (StatusCode::BAD_REQUEST, "invalid_json"));
        let message = response.1["message"].as_str().unwrap();
        assert!(
            message.contains("address_source") && message.contains(reason),
            "{message}"
        );
    }
    assert_eq!(
        error(
            &register(&app, {
                let mut body = registration(&app, 5);
                body["invite"] = json!("unasked");
                body
            })
            .await
        ),
        (StatusCode::FORBIDDEN, "invalid_invite")
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM projects").await, 2);
    assert_eq!(number(&app, "SELECT COUNT(*) FROM access").await, 2);
}

fn invite_only(codes: &[&str]) -> Value {
    let mut settings = open_house();
    settings["registration"] = json!("invite");
    settings["invite_hashes"] = json!(
        codes
            .iter()
            .map(|code| hex::encode(payroof::security::secret::hash(code)))
            .collect::<Vec<_>>()
    );
    settings
}

fn invited(app: &App, seed: u8, code: &str) -> Value {
    let mut body = registration(app, seed);
    body["invite"] = json!(code);
    body
}

#[tokio::test]
async fn an_invite_registers_exactly_one_project() {
    let app = app(invite_only(&["first", "second"])).await;
    assert_eq!(
        error(&register(&app, registration(&app, 1)).await),
        (StatusCode::FORBIDDEN, "invite_required")
    );
    assert_eq!(
        error(&register(&app, invited(&app, 1, "guess")).await),
        (StatusCode::FORBIDDEN, "invalid_invite")
    );
    assert_eq!(
        register(&app, invited(&app, 1, "first")).await.0,
        StatusCode::CREATED
    );
    assert_eq!(
        error(&register(&app, invited(&app, 2, "first")).await),
        (StatusCode::CONFLICT, "invite_used")
    );
    // A refused registration spends nothing.
    assert_eq!(
        error(&register(&app, invited(&app, 1, "second")).await),
        (StatusCode::CONFLICT, "project_exists")
    );
    assert_eq!(
        register(&app, invited(&app, 2, "second")).await.0,
        StatusCode::CREATED
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM projects").await, 2);
}

#[tokio::test]
async fn concurrent_use_of_one_invite_creates_one_project() {
    let db = Database::new();
    let app = open(invite_only(&["only"]), Some(&db.0)).await.unwrap();
    let (a, b) = tokio::join!(
        register(&app, invited(&app, 1, "only")),
        register(&app, invited(&app, 2, "only"))
    );
    let mut statuses = [a.0.as_u16(), b.0.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [201, 409], "{a:?} {b:?}");
    assert_eq!(number(&app, "SELECT COUNT(*) FROM projects").await, 1);
    assert_eq!(number(&app, "SELECT COUNT(*) FROM access").await, 1);
    app.db.close().await;
}

#[tokio::test]
async fn concurrent_registrations_of_one_source_or_key_create_one_project() {
    let db = Database::new();
    let app = open(open_house(), Some(&db.0)).await.unwrap();
    let mut other = registration(&app, 2);
    other["address_source"]["xpub"] = json!(xpub(1));
    let (a, b) = tokio::join!(register(&app, registration(&app, 1)), register(&app, other));
    let loser = if a.0 == StatusCode::CREATED { b } else { a };
    assert_eq!(
        error(&loser),
        (StatusCode::CONFLICT, "address_source_in_use")
    );
    let mut renamed = registration(&app, 3);
    renamed["address_source"]["xpub"] = json!(xpub(4));
    let (a, b) = tokio::join!(
        register(&app, registration(&app, 3)),
        register(&app, renamed)
    );
    let loser = if a.0 == StatusCode::CREATED { b } else { a };
    assert_eq!(error(&loser), (StatusCode::CONFLICT, "project_exists"));
    assert_eq!(number(&app, "SELECT COUNT(*) FROM projects").await, 2);
    assert_eq!(number(&app, "SELECT COUNT(*) FROM access").await, 2);
    app.db.close().await;
}

#[tokio::test]
async fn closed_registration_and_a_low_disk_refuse_new_projects() {
    let mut closed = settings();
    closed["registration"] = json!("closed");
    let app = app(closed).await;
    assert_eq!(
        error(&register(&app, registration(&app, 1)).await),
        (StatusCode::FORBIDDEN, "registration_closed")
    );
    let db = Database::new();
    let mut full = settings();
    full["database"] = json!(format!("sqlite://{}", db.0.display()));
    full["addresses"] = json!({"min_free_bytes": 1_u64 << 62});
    let app = open(full, Some(&db.0)).await.unwrap();
    assert_eq!(
        error(&register(&app, registration(&app, 1)).await),
        (StatusCode::INSUFFICIENT_STORAGE, "storage_low")
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM projects").await, 0);
    app.db.close().await;
}

/// Pays `address` with the retained minimum and confirms it.
async fn pay(app: &App, node: &Node, tx: u64, address: &str) {
    node.mine(now(), vec![native(tx, address, MINIMUM)]);
    node.mine(now(), vec![]);
    scan(app, CHAIN).await;
}

#[tokio::test]
async fn the_address_feed_pages_and_later_returns_only_what_is_new() {
    let node = Node::start(31337).await;
    let mut settings = settings();
    settings["chains"] = json!([chain(CHAIN, &node.url)]);
    let app = app(settings).await;
    let token = bip32(&app, "main", 1).await;
    let other = bip32(&app, "main", 2).await;
    node.mine(now(), vec![]);
    scan(&app, CHAIN).await;
    let feed = "/v1/addresses";
    let (status, empty) = get(&app, feed, &token).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["items"], json!([]));
    assert_eq!(empty["has_more"], false);
    let mut addresses = Vec::new();
    for reference in ["a", "b", "c", "d"] {
        let (_, allocated) = put(&app, &token, reference).await;
        addresses.push(destination(&allocated, CHAIN));
    }
    // Paid in another order than allocated.
    for (tx, i) in [(1, 2), (2, 0), (3, 1)] {
        pay(&app, &node, tx, &addresses[i]).await;
    }
    let (_, first) = get(&app, &format!("{feed}?limit=2"), &token).await;
    assert_eq!(
        first["items"],
        json!([{"chain":CHAIN,"index":2},{"chain":CHAIN,"index":0}])
    );
    assert_eq!(first["has_more"], true);
    let next = first["next_cursor"].as_str().unwrap();
    let (_, second) = get(&app, &format!("{feed}?limit=2&cursor={next}"), &token).await;
    assert_eq!(second["items"], json!([{"chain":CHAIN,"index":1}]));
    assert_eq!(second["has_more"], false);
    let end = second["next_cursor"].as_str().unwrap().to_owned();
    let (_, nothing) = get(&app, &format!("{feed}?cursor={end}"), &token).await;
    assert_eq!(
        nothing,
        json!({"items":[],"next_cursor":end.as_str(),"has_more":false})
    );
    // A second payment to a known address adds nothing; a new address is appended.
    pay(&app, &node, 4, &addresses[0]).await;
    pay(&app, &node, 5, &addresses[3]).await;
    let (_, later) = get(&app, &format!("{feed}?cursor={end}"), &token).await;
    assert_eq!(later["items"], json!([{"chain":CHAIN,"index":3}]));

    // The other project sees nothing of it, and its cursor is its own.
    let (_, theirs) = get(&app, feed, &other).await;
    assert_eq!(theirs["items"], json!([]));
    assert_eq!(
        error(&get(&app, &format!("{feed}?cursor={end}"), &other).await),
        (StatusCode::BAD_REQUEST, "invalid_cursor")
    );
    assert_eq!(
        error(&get(&app, &format!("{feed}?cursor=x.y"), &token).await),
        (StatusCode::BAD_REQUEST, "invalid_cursor")
    );
    for query in ["limit=0", "limit=1001"] {
        assert_eq!(
            error(&get(&app, &format!("{feed}?{query}"), &token).await),
            (StatusCode::BAD_REQUEST, "invalid_page"),
            "{query}"
        );
    }
    for query in ["limit=-1", "bogus=1"] {
        let (status, _) = get(&app, &format!("{feed}?{query}"), &token).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
    let references = credential(&app, &[Permission::References]).await;
    assert_eq!(
        error(&get(&app, feed, &references).await),
        (StatusCode::FORBIDDEN, "permission_denied")
    );
    assert_eq!(get(&app, feed, "").await.0, StatusCode::UNAUTHORIZED);
}

/// Fixed windows end on the minute; a test that fills one must not straddle it.
async fn within_one_minute() {
    let second = now() % 60;
    if second >= 57 {
        let rest = u64::try_from(61 - second).unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(rest)).await;
    }
}

#[tokio::test]
async fn each_project_has_its_own_budgets_and_so_does_the_address_feed() {
    let mut settings = settings();
    settings["limits"]["reads_per_minute"] = json!(2);
    settings["limits"]["address_reads_per_minute"] = json!(1);
    let app = app(settings).await;
    ready(&app).await;
    let main = bip32(&app, "main", 1).await;
    let other = bip32(&app, "main", 2).await;
    within_one_minute().await;
    let feed = "/v1/addresses";
    let view = "/v1/project";
    assert_eq!(get(&app, feed, &main).await.0, StatusCode::OK);
    assert_eq!(
        error(&get(&app, feed, &main).await),
        (StatusCode::TOO_MANY_REQUESTS, "rate_limited")
    );
    for _ in 0..2 {
        assert_eq!(get(&app, view, &main).await.0, StatusCode::OK);
    }
    assert_eq!(
        get(&app, view, &main).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    // A second credential of the project shares the budget; another project does not.
    let second = credential(&app, &ALL).await;
    assert_eq!(
        get(&app, view, &second).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(get(&app, view, &other).await.0, StatusCode::OK);
    assert_eq!(get(&app, feed, &other).await.0, StatusCode::OK);
}

#[tokio::test]
async fn requests_without_a_live_credential_count_for_the_client_network() {
    let mut settings = settings();
    settings["limits"]["reads_per_minute"] = json!(2);
    let app = app(settings).await;
    let token = bip32(&app, "main", 1).await;
    let view = "/v1/project";
    let from = |client: &'static str, token: String| {
        let app = app.clone();
        async move { send(&app, "GET", view, &token, None, Some(client)).await.0 }
    };
    within_one_minute().await;
    // Each unknown token would otherwise be a fresh identity, and so would each address of a /64.
    for (i, client) in ["2001:db8::1", "2001:db8::2"].into_iter().enumerate() {
        let fake = format!("prf_{i:0>43}");
        assert_eq!(from(client, fake).await, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(
        from("2001:db8::ffff:1", "not-a-token".into()).await,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        from("2001:db8:0:1::1", String::new()).await,
        StatusCode::UNAUTHORIZED
    );
    // A live credential keeps a budget of its own.
    assert_eq!(from("2001:db8::1", token).await, StatusCode::OK);
}

#[tokio::test]
async fn a_full_client_table_makes_new_clients_share_one_budget() {
    let mut settings = settings();
    settings["limits"]["reads_per_minute"] = json!(1);
    settings["limits"]["rate_limit_entries"] = json!(2);
    let app = app(settings).await;
    let read = |client: &'static str| {
        let app = app.clone();
        async move {
            send(&app, "GET", "/v1/project", "", None, Some(client))
                .await
                .0
        }
    };
    within_one_minute().await;
    assert_eq!(read("192.0.2.1").await, StatusCode::UNAUTHORIZED);
    assert_eq!(read("192.0.2.2").await, StatusCode::UNAUTHORIZED);
    assert_eq!(read("192.0.2.3").await, StatusCode::UNAUTHORIZED);
    assert_eq!(read("192.0.2.4").await, StatusCode::TOO_MANY_REQUESTS);
    // Those already counted keep their own.
    assert_eq!(read("192.0.2.1").await, StatusCode::TOO_MANY_REQUESTS);
}

#[tokio::test]
async fn request_text_never_selects_a_rate_bucket() {
    let app = app(settings()).await;
    let body = json!({"signature":"x","name":"n"});
    within_one_minute().await;
    let mut statuses = Vec::new();
    for n in 0..=app.config.limits.recovery_per_minute {
        let path = format!("/v1/recovery/rcv_{n}");
        statuses.push(
            send(&app, "PUT", &path, "", Some(body.clone()), None)
                .await
                .0,
        );
    }
    assert_eq!(
        statuses.last(),
        Some(&StatusCode::TOO_MANY_REQUESTS),
        "distinct recovery ids share one budget: {statuses:?}"
    );
}

#[tokio::test]
async fn authentication_and_access_listing_are_read_only() {
    use axum::{extract::State, http::HeaderMap};

    let (app, token) = seeded().await;
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    run(&app, "PRAGMA query_only=ON").await;
    assert!(
        sqlx::query("UPDATE access SET name='changed'")
            .execute(&app.db)
            .await
            .is_err()
    );
    // The app has a single connection, so total_changes() is comparable across acquisitions.
    let before = number(&app, "SELECT total_changes()").await;
    let project_id = number(&app, "SELECT id FROM projects").await;
    for permission in ALL {
        let authenticated = http::auth::auth(&app, &headers, Some(permission))
            .await
            .unwrap();
        assert_eq!(authenticated.project_id, project_id);
    }
    let axum::Json(listed) = http::access::list(State(app.clone()), headers)
        .await
        .unwrap();
    assert_eq!(number(&app, "SELECT total_changes()").await, before);
    let listed = listed["items"].as_array().unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(
        listed[0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["created_at", "id", "name", "permissions"]
    );
    assert!(listed[0]["id"].as_str().unwrap().starts_with("acc_"));
    assert_eq!(listed[0]["name"], "test");
    assert_eq!(listed[0]["permissions"], json!(ALL));
}

#[tokio::test]
async fn references_are_isolated_by_project_and_revocation_ends_access() {
    let (app, a) = seeded().await;
    let b = bip32(&app, "main", 2).await;
    let (status, first) = put(&app, &a, "ORDER-42").await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, theirs) = put(&app, &b, "ORDER-42").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_ne!(first["destinations"], theirs["destinations"]);
    let own = access_path(&app, &a).await;
    assert_eq!(
        request(&app, "DELETE", &own, &a).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(put(&app, &a, "ORDER-43").await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn altcha_replay_is_durable() {
    let app = app(settings()).await;
    let payload = solved(&app, "pairing");
    http::altcha::consume(&app, &payload, "pairing")
        .await
        .unwrap();
    assert!(
        http::altcha::consume(&app, &payload, "pairing")
            .await
            .is_err()
    );
    assert!(
        http::altcha::consume(&app, &payload, "recovery")
            .await
            .is_err()
    );
}

#[test]
fn raw_body_mac() {
    use payroof::crypto::webhook::*;
    let body = br#"{ "amount": "42" }"#;
    let s = sign_webhook(&[1; 32], 1000, body);
    assert!(verify_webhook(&[1; 32], 1000, body, &s, 1001).is_ok());
    assert!(verify_webhook(&[1; 32], 1000, br#"{"amount":"42"}"#, &s, 1001).is_err());
    assert!(verify_webhook(&[1; 32], 1000, body, &s, 1301).is_err());
}

async fn begin_recovery(app: &App, seed: u8) -> Value {
    let body = json!({"recovery_public_key":recovery_key(seed),"altcha":proof(app, "recovery")});
    let (status, started) = post(app, "/v1/recovery", body, "").await;
    assert!(status.is_success(), "{started}");
    started
}

/// The completion of a recovery, signed by the key of `seed` for `origin`.
fn signed(seed: u8, origin: &str, started: &Value) -> (String, Value) {
    let id = started["id"].as_str().unwrap();
    let nonce = started["challenge"].as_str().unwrap();
    let message = payroof::crypto::recovery::recovery_message(origin, id, nonce);
    let signature = URL_SAFE_NO_PAD.encode(owner(seed).sign(message.as_bytes()).to_bytes());
    (
        format!("/v1/recovery/{id}"),
        json!({"signature":signature,"name":"Recovered"}),
    )
}

async fn complete(app: &App, (path, body): (String, Value)) -> (StatusCode, Value) {
    send(app, "PUT", &path, "", Some(body), None).await
}

#[tokio::test]
async fn recovery_accepts_a_configured_origin_alias_only() {
    let mut settings = settings();
    settings["origin_aliases"] = json!(["http://192.168.1.20:8080"]);
    let app = app(settings).await;
    assert_eq!(
        register(&app, registration(&app, 76)).await.0,
        StatusCode::CREATED
    );
    let unlisted = signed(76, "http://10.0.0.9:8080", &begin_recovery(&app, 76).await);
    assert_eq!(complete(&app, unlisted).await.0, StatusCode::UNAUTHORIZED);
    let aliased = signed(
        76,
        "http://192.168.1.20:8080",
        &begin_recovery(&app, 76).await,
    );
    let (status, recovered) = complete(&app, aliased).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(recovered["project"]["name"], "main");
}

#[tokio::test]
async fn recovery_is_origin_bound_one_use_and_expiring() {
    let mut settings = settings();
    settings["limits"]["recovery_per_minute"] = json!(100);
    let app = app(settings).await;
    assert_eq!(
        register(&app, registration(&app, 77)).await.0,
        StatusCode::CREATED
    );
    let origin = app.config.origin.clone();
    let started = begin_recovery(&app, 77).await;
    let elsewhere = signed(77, "https://other.example", &started);
    assert_eq!(complete(&app, elsewhere).await.0, StatusCode::UNAUTHORIZED);
    // Another key's signature over the same challenge does not recover this project.
    let stranger = signed(78, &origin, &started);
    assert_eq!(complete(&app, stranger).await.0, StatusCode::UNAUTHORIZED);
    let (first, second) = tokio::join!(
        complete(&app, signed(77, &origin, &started)),
        complete(&app, signed(77, &origin, &started))
    );
    let mut statuses = [first.0.as_u16(), second.0.as_u16()];
    statuses.sort_unstable();
    assert_eq!(statuses, [200, 410]);
    let recovered = if first.0 == StatusCode::OK {
        first.1
    } else {
        second.1
    };
    assert_eq!(
        recovered["access"]["permissions"],
        json!(["references", "addresses", "webhooks", "access"])
    );
    let token = recovered["access"]["token"].as_str().unwrap();
    assert_eq!(get(&app, "/v1/project", token).await.0, StatusCode::OK);

    let expired = signed(77, &origin, &begin_recovery(&app, 77).await);
    run(
        &app,
        "UPDATE recovery_challenges SET expires_at=0 WHERE used_at IS NULL",
    )
    .await;
    assert_eq!(
        error(&complete(&app, expired).await),
        (StatusCode::GONE, "recovery_challenge_expired")
    );
}

async fn pair(app: &App, name: &str, permissions: Value) -> Value {
    let body = json!({"name":name,"permissions":permissions,"altcha":proof(app, "pairing")});
    let (status, pair) = post(app, "/v1/pairings", body, "").await;
    assert_eq!(status, StatusCode::CREATED, "{pair}");
    pair
}

/// The public metadata of a pairing, with the headers every response carries.
async fn metadata(app: &App, id: &str) -> (StatusCode, String) {
    let response = http::router(app.clone())
        .oneshot(
            Request::builder()
                .uri(format!("/v1/pairings/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["content-type"], "application/json");
    assert!(response.headers().contains_key("x-request-id"));
    let body = to_bytes(response.into_body(), 32768).await.unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn pairing_shows_metadata_and_its_token_is_taken_once() {
    let (app, owner) = seeded().await;
    let script = "<script>alert('x')</script>";
    let pair = pair(&app, script, json!(["references"])).await;
    let id = pair["id"].as_str().unwrap();
    let secret = pair["poll_secret"].as_str().unwrap();
    let stored: Vec<u8> = sqlx::query_scalar("SELECT poll_hash FROM pairings")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(stored, payroof::security::secret::hash(secret));
    assert_ne!(stored, secret.as_bytes());
    let (status, body) = metadata(&app, id).await;
    assert_eq!(status, StatusCode::OK);
    let shown: Value = serde_json::from_str(&body).unwrap();
    // The app got the same object, and what only it needs.
    let mut public = pair.clone();
    for private in ["url", "poll_secret", "retry_after"] {
        assert!(public.as_object_mut().unwrap().remove(private).is_some());
    }
    assert_eq!(shown, public);
    assert_eq!(shown["name"], script);
    assert_eq!(shown["permissions"], json!(["references"]));
    assert_eq!(
        pair["url"],
        format!("{}/v1/pairings/{id}", app.config.origin)
    );
    assert!(!body.contains(secret));
    assert!(!body.contains(&owner));
    assert_eq!(number(&app, "SELECT COUNT(*) FROM access").await, 1);
    assert_eq!(
        request(&app, "PUT", &format!("/v1/pairings/{id}"), &owner)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    let token_path = format!("/v1/pairings/{id}/token");
    let (a, b) = tokio::join!(
        request(&app, "POST", &token_path, secret),
        request(&app, "POST", &token_path, secret)
    );
    assert_eq!(
        usize::from(a.1.get("access").is_some()) + usize::from(b.1.get("access").is_some()),
        1
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM access").await, 2);
    let retrieved = if a.1.get("access").is_some() {
        a.1
    } else {
        b.1
    };
    assert_eq!(retrieved["access"]["permissions"], json!(["references"]));
    assert_eq!(retrieved["project"], json!({"id":"prj_1","name":"main"}));
    run(&app, "UPDATE pairings SET last_poll=0").await;
    assert_eq!(
        request(&app, "POST", &token_path, secret).await.0,
        StatusCode::GONE
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM webhooks").await, 0);
}

#[tokio::test]
async fn pairing_requires_access_permission_and_a_live_approver() {
    let (app, owner) = seeded().await;
    let restricted = credential(&app, &[Permission::References]).await;
    let pair = pair(&app, "app", json!(["addresses"])).await;
    let path = format!("/v1/pairings/{}", pair["id"].as_str().unwrap());
    let secret = pair["poll_secret"].as_str().unwrap();
    let poll_path = format!("{path}/token");
    assert_eq!(
        request(&app, "PUT", &path, &restricted).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        request(&app, "POST", &poll_path, "wrong-secret").await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, pending) = request(&app, "POST", &poll_path, secret).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(pending["status"], "pending");
    assert_eq!(
        request(&app, "POST", &poll_path, secret).await.0,
        StatusCode::TOO_MANY_REQUESTS
    );
    assert_eq!(
        request(&app, "PUT", &path, &owner).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&app, "PUT", &path, &owner).await.0,
        StatusCode::CONFLICT
    );
    let own = access_path(&app, &owner).await;
    assert_eq!(
        request(&app, "DELETE", &own, &owner).await.0,
        StatusCode::NO_CONTENT
    );
    run(&app, "UPDATE pairings SET last_poll=0").await;
    assert_eq!(
        error(&request(&app, "POST", &poll_path, secret).await),
        (StatusCode::CONFLICT, "pairing_approver_revoked")
    );
    for resource in ["addresses", "access", "webhooks"] {
        let path = format!("/v1/{resource}");
        assert_eq!(
            request(&app, "GET", &path, &restricted).await.0,
            StatusCode::FORBIDDEN,
            "{resource}"
        );
    }
    let restricted_path = access_path(&app, &restricted).await;
    assert_eq!(
        request(&app, "DELETE", &restricted_path, &restricted)
            .await
            .0,
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn pairing_approval_never_exceeds_the_approver() {
    let (app, _) = seeded().await;
    let approver = credential(&app, &[Permission::Access]).await;
    let path = |pair: Value| format!("/v1/pairings/{}", pair["id"].as_str().unwrap());
    let broader = path(pair(&app, "app", json!(["access", "webhooks"])).await);
    assert_eq!(
        error(&request(&app, "PUT", &broader, &approver).await),
        (StatusCode::FORBIDDEN, "permission_denied")
    );
    let (_, shown) = request(&app, "GET", &broader, "").await;
    assert_eq!(shown["status"], "pending");
    let within = path(pair(&app, "app", json!(["access"])).await);
    assert_eq!(
        request(&app, "PUT", &within, &approver).await.0,
        StatusCode::NO_CONTENT
    );
}

#[tokio::test]
async fn an_unavailable_pairing_is_safe_json() {
    let app = app(settings()).await;
    let pair = pair(&app, "expired", json!(["references"])).await;
    run(&app, "UPDATE pairings SET expires_at=0").await;
    for (id, status, code) in [
        (
            pair["id"].as_str().unwrap(),
            StatusCode::GONE,
            "pairing_expired",
        ),
        ("pair_missing", StatusCode::NOT_FOUND, "not_found"),
    ] {
        let (got, body) = metadata(&app, id).await;
        assert_eq!(got, status);
        let error: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(error["error"], code);
        assert!(!body.contains("poll_secret"));
        assert!(!body.contains("project"));
    }
}

#[tokio::test]
async fn the_route_surface_and_bodies_are_strict() {
    let (app, token) = seeded().await;
    for (method, path, status) in [
        ("GET", "/v1/main", StatusCode::NOT_FOUND),
        ("GET", "/v1/projects/main", StatusCode::NOT_FOUND),
        ("GET", "/v1/projects", StatusCode::METHOD_NOT_ALLOWED),
        (
            "GET",
            "/v1/references/ORDER-1/transfers",
            StatusCode::NOT_FOUND,
        ),
        ("GET", "/pair/missing", StatusCode::NOT_FOUND),
        (
            "POST",
            "/v1/pairings/missing/approve",
            StatusCode::NOT_FOUND,
        ),
        ("POST", "/v1/pairings/missing/deny", StatusCode::NOT_FOUND),
        (
            "POST",
            "/v1/pairings/missing/token",
            StatusCode::UNAUTHORIZED,
        ),
        ("PUT", "/v1/access", StatusCode::METHOD_NOT_ALLOWED),
        (
            "PATCH",
            "/v1/webhooks/missing",
            StatusCode::METHOD_NOT_ALLOWED,
        ),
    ] {
        assert_eq!(
            request(&app, method, path, &token).await.0,
            status,
            "{method} {path}"
        );
    }
    assert_eq!(
        request(&app, "GET", "/v1/altcha?purpose=project_create", "")
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        request(&app, "GET", "/v1/altcha?purpose=project", "")
            .await
            .0,
        StatusCode::OK
    );
    for permissions in [
        json!(["activity"]),
        json!(["settings"]),
        json!(["tokens"]),
        json!(["access", "access"]),
        json!([]),
    ] {
        let body = json!({"name":"app","permissions":permissions,"altcha":proof(&app, "pairing")});
        assert_eq!(
            post(&app, "/v1/pairings", body, "").await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let response = send(
        &app,
        "PUT",
        "/v1/pairings/missing",
        &token,
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(
        error(&response),
        (StatusCode::BAD_REQUEST, "unexpected_body")
    );
}

#[tokio::test]
async fn every_chain_of_a_bip32_project_has_the_same_address() {
    let mut settings = settings();
    settings["chains"] = json!([
        chain(CHAIN, "http://127.0.0.1:1"),
        chain(OTHER_CHAIN, "http://127.0.0.1:1")
    ]);
    let app = app(settings).await;
    ready(&app).await;
    let token = bip32(&app, "main", 1).await;
    let (_, view) = get(&app, "/v1/project", &token).await;
    assert_eq!(view["chains"][0]["id"], CHAIN);
    assert_eq!(view["chains"][1]["id"], OTHER_CHAIN);
    let (status, allocated) = put(&app, &token, "order").await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(allocated["destinations"].as_array().unwrap().len(), 2);
    assert_eq!(
        destination(&allocated, CHAIN),
        destination(&allocated, OTHER_CHAIN)
    );
}

#[tokio::test]
async fn webhooks_are_created_listed_and_deleted_and_production_refuses_private_urls() {
    let (app, token) = seeded().await;
    let path = "/v1/webhooks";
    let body = json!({"url":"http://127.0.0.1:9000/events","events":["seen","confirmed"]});
    let (status, created) = post(&app, path, body.clone(), &token).await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(created["secret"].as_str().unwrap().starts_with("whsec_"));
    let (status, listed) = get(&app, path, &token).await;
    assert_eq!(status, StatusCode::OK);
    // The list shows the created object without its secret.
    let mut shown = created.clone();
    shown.as_object_mut().unwrap().remove("secret");
    assert_eq!(listed["items"], json!([shown]));
    let id_path = format!("{path}/{}", created["id"].as_str().unwrap());
    assert_eq!(
        request(&app, "DELETE", &id_path, &token).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        request(&app, "DELETE", &id_path, &token).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(get(&app, path, &token).await.1["items"], json!([]));

    // The same database behind a production configuration.
    let mut production = settings();
    production["development"] = json!(false);
    production["origin"] = json!("https://pay.example.org");
    production["chains"][0]["rpc"] = json!("https://rpc.example.org");
    let app: App = std::sync::Arc::new(state(app.db.clone(), parse(production)));
    for body in [
        body,
        json!({"url":"https://127.0.0.1/events","events":["seen"]}),
    ] {
        assert_eq!(
            error(&post(&app, path, body, &token).await),
            (StatusCode::BAD_REQUEST, "invalid_webhook_url")
        );
    }
}

#[tokio::test]
async fn the_body_limit_and_worker_readiness_are_reported() {
    let mut settings = settings();
    settings["limits"]["general_body"] = json!(64);
    let app = app(settings).await;
    let token = bip32(&app, "main", 1).await;
    let response = post(
        &app,
        "/v1/webhooks",
        json!({"url":"x".repeat(100),"events":["seen"]}),
        &token,
    )
    .await;
    assert_eq!(
        error(&response),
        (StatusCode::PAYLOAD_TOO_LARGE, "body_too_large")
    );
    assert_eq!(
        request(&app, "GET", "/readyz", "").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    for name in ["scanner:eip155:31337", "delivery"] {
        sqlx::query("INSERT INTO worker_state(name,healthy,heartbeat) VALUES(?,1,?)")
            .bind(name)
            .bind(now())
            .execute(&app.db)
            .await
            .unwrap();
    }
    run(&app, "UPDATE chain_state SET healthy=1").await;
    assert_eq!(request(&app, "GET", "/readyz", "").await.0, StatusCode::OK);
}

#[tokio::test]
async fn corrupted_persisted_permissions_fail_closed() {
    let (app, token) = seeded().await;
    // The schema forbids the change; only corruption can do it.
    run(&app, "DROP TRIGGER immutable_permissions").await;
    for stored in ["[\"references\",\"root\"]", "not json", "[]"] {
        sqlx::query("UPDATE access SET permissions_json=?")
            .bind(stored)
            .execute(&app.db)
            .await
            .unwrap();
        let (status, _) = get(&app, "/v1/project", &token).await;
        assert!(!status.is_success(), "{stored}: {status}");
    }
}

#[tokio::test]
async fn the_access_list_hides_revoked_entries_and_revocation_is_scoped() {
    let (app, a) = seeded().await;
    let b = credential(&app, &ALL).await;
    let other = bip32(&app, "other", 3).await;
    let path = "/v1/access";
    let (status, list) = get(&app, path, &a).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list["items"].as_array().unwrap().len(), 2);
    let revoked = access_path(&app, &b).await;
    for _ in 0..2 {
        assert_eq!(
            request(&app, "DELETE", &revoked, &a).await.0,
            StatusCode::NO_CONTENT
        );
    }
    let (_, list) = get(&app, path, &a).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let id = &revoked[revoked.rfind('/').unwrap() + 1..];
    assert!(!list.to_string().contains(id));
    assert_eq!(get(&app, path, &b).await.0, StatusCode::UNAUTHORIZED);
    let foreign = access_path(&app, &other).await;
    assert_eq!(
        request(&app, "DELETE", &foreign, &a).await.0,
        StatusCode::NOT_FOUND
    );
    let missing = format!("{path}/acc_missing");
    assert_eq!(
        request(&app, "DELETE", &missing, &a).await.0,
        StatusCode::NOT_FOUND
    );
    let (_, list) = get(&app, "/v1/access", &other).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn access_is_created_from_a_subset_listed_without_token_and_revocable() {
    let (app, a) = seeded().await;
    let path = "/v1/access";
    let feed = "/v1/addresses";
    let body = json!({"name":"Reader","permissions":["addresses","access"]});
    let (status, created) = post(&app, path, body, &a).await;
    assert_eq!(status, StatusCode::CREATED);
    let (id, token) = (
        created["id"].as_str().unwrap(),
        created["token"].as_str().unwrap(),
    );
    assert!(id.starts_with("acc_") && token.starts_with("prf_"));
    assert_eq!(created["name"], "Reader");
    assert_eq!(created["permissions"], json!(["addresses", "access"]));
    assert!(created["created_at"].as_str().unwrap().ends_with('Z'));
    // Works only for its own permissions.
    assert_eq!(get(&app, feed, token).await.0, StatusCode::OK);
    assert_eq!(
        error(&get(&app, "/v1/webhooks", token).await),
        (StatusCode::FORBIDDEN, "permission_denied")
    );
    // No escalation beyond the caller's own permissions; a subset is fine.
    let broader = json!({"name":"Bad","permissions":["addresses","webhooks"]});
    assert_eq!(
        error(&post(&app, path, broader, token).await),
        (StatusCode::FORBIDDEN, "permission_denied")
    );
    let narrow = json!({"name":"Narrow","permissions":["addresses"]});
    assert_eq!(post(&app, path, narrow, token).await.0, StatusCode::CREATED);
    for body in [
        json!({"name":"","permissions":["addresses"]}),
        json!({"name":" padded ","permissions":["addresses"]}),
        json!({"name":"bad\nname","permissions":["addresses"]}),
        json!({"name":"x".repeat(101),"permissions":["addresses"]}),
        json!({"name":"n","permissions":[]}),
        json!({"name":"n","permissions":["addresses","addresses"]}),
    ] {
        let response = post(&app, path, body, &a).await;
        assert_eq!(response.0, StatusCode::BAD_REQUEST, "{}", response.1);
    }
    for body in [
        json!({"name":"n","permissions":["root"]}),
        json!({"name":"n","permissions":["addresses"],"extra":1}),
        json!({"permissions":["addresses"]}),
    ] {
        assert_eq!(
            error(&post(&app, path, body, &a).await),
            (StatusCode::BAD_REQUEST, "invalid_json")
        );
    }
    let other = bip32(&app, "other", 3).await;
    let body = json!({"name":"n","permissions":["addresses"]});
    // It lands in the project of the token, never in this one.
    assert_eq!(
        post(&app, path, body.clone(), &other).await.0,
        StatusCode::CREATED
    );
    assert_eq!(post(&app, path, body, "").await.0, StatusCode::UNAUTHORIZED);
    let (_, list) = get(&app, path, &a).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 3);
    assert!(!list.to_string().contains(token) && !list.to_string().contains("\"token\""));
    assert_eq!(
        request(&app, "DELETE", &format!("{path}/{id}"), &a).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(get(&app, feed, token).await.0, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_project_holds_a_bounded_number_of_live_credentials() {
    let (app, token) = seeded().await;
    let mut tx = payroof::db::write(&app.db).await.unwrap();
    for _ in 1..http::auth::MAX_ACCESS {
        http::auth::issue(&mut tx, 1, "extra", &ALL).await.unwrap();
    }
    tx.commit().await.unwrap();
    let path = "/v1/access";
    let new = json!({"name":"One too many","permissions":["addresses"]});
    assert_eq!(
        error(&post(&app, path, new.clone(), &token).await),
        (StatusCode::CONFLICT, "access_limit")
    );
    // Revoking one makes room.
    let (_, listed) = get(&app, path, &token).await;
    let victim = listed["items"][1]["id"].as_str().unwrap().to_owned();
    assert_eq!(
        request(&app, "DELETE", &format!("{path}/{victim}"), &token)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(post(&app, path, new, &token).await.0, StatusCode::CREATED);
}

#[tokio::test]
async fn the_home_page_and_the_guide_name_this_server() {
    let app = app(settings()).await;
    let get = async |path: &str, agent: &str, tag: Option<&str>| {
        let mut request = Request::builder().uri(path).header("user-agent", agent);
        if let Some(tag) = tag {
            request = request.header("if-none-match", tag);
        }
        let response = http::router(app.clone())
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let (parts, body) = response.into_parts();
        let body = to_bytes(body, usize::MAX).await.unwrap();
        (parts, String::from_utf8_lossy(&body).into_owned())
    };
    let origin = app.config.origin.trim_end_matches('/').to_owned();

    let (parts, page) = get("/", "Mozilla/5.0", None).await;
    assert_eq!(parts.status, StatusCode::OK);
    assert_eq!(parts.headers["content-type"], "text/html; charset=utf-8");
    assert!(page.contains(&format!("{origin}/llms.txt")) && !page.contains("@ORIGIN@"));
    // Every file the page names is served, and a browser that has it gets a short answer.
    for part in page.split("=\"/").skip(1) {
        let path = format!("/{}", part.split('"').next().unwrap());
        let (parts, _) = get(&path, "Mozilla/5.0", None).await;
        assert_eq!(parts.status, StatusCode::OK, "{path}");
        let tag = parts.headers["etag"].to_str().unwrap().to_owned();
        let (parts, body) = get(&path, "Mozilla/5.0", Some(&tag)).await;
        assert_eq!(parts.status, StatusCode::NOT_MODIFIED, "{path}");
        assert!(body.is_empty());
    }
    let (_, guide) = get("/llms.txt", "Mozilla/5.0", None).await;
    assert!(guide.contains(&format!("\nAPI: {origin}\n")));
    assert_eq!(get("/", "curl/8.14.1", None).await.1, guide);
    assert_eq!(
        get("/nothing", "x", None).await.0.status,
        StatusCode::NOT_FOUND
    );
}
