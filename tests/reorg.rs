//! Reorgs around the end of an address's life and around the oldest kept block.
mod common;
use common::*;
use payroof::{maintenance::lifecycle, scanner, time::now};
use serde_json::{Value, json};

async fn setup() -> (payroof::App, String, Node, Database, Value) {
    let node = Node::start(31337).await;
    let db = Database::new();
    let mut settings = settings();
    settings["chains"] = json!([chain(CHAIN, &node.url)]);
    let app = open(settings.clone(), Some(&db.0)).await.unwrap();
    let token = bip32(&app, "shop", 1).await;
    (app, token, node, db, settings)
}

async fn transfer(app: &payroof::App) -> (String, String) {
    sqlx::query_as("SELECT id,state FROM transfers")
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_payment_mined_again_after_the_deadline_finds_its_address_and_keeps_its_id() {
    let (app, token, node, db, settings) = setup().await;
    node.mine(now() - 300, vec![]);
    scan(&app, CHAIN).await;
    let (_, body) = put(&app, "shop", &token, "ORDER").await;
    let address = destination(&body, CHAIN);
    node.mine(now() - 200, vec![native(1, &address, 5000)]);
    scan(&app, CHAIN).await;
    let (id, _) = transfer(&app).await;
    let until = now() - 100;
    run(&app, "UPDATE addresses SET watch_until=unixepoch()-100").await;
    lifecycle::expire(&app).await.unwrap();

    // The block is replaced by one without the payment, and the chain moves past the deadline.
    node.drop_from(2);
    node.mine(until + 1, vec![]);
    for _ in 0..3 {
        node.mine(until + 2, vec![]);
    }
    scan(&app, CHAIN).await;
    assert_eq!(transfer(&app).await, (id.clone(), "orphaned".into()));
    // Orphaned rows block the deletion and outlive the kept blocks for a day.
    run(&app, "UPDATE chain_state SET next_height=next_height+2000").await;
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 0);
    assert_eq!(lifecycle::delete_expired(&app).await.unwrap(), 0);
    run(&app, "UPDATE chain_state SET next_height=next_height-2000").await;

    // Restarted, the payment is mined again, later than the address was watched.
    app.db.close().await;
    let app = open(settings, Some(&db.0)).await.unwrap();
    node.mine(until + 50, vec![native(1, &address, 5000)]);
    node.mine(until + 60, vec![]);
    scan(&app, CHAIN).await;
    assert_eq!(transfer(&app).await, (id, "confirmed".into()));
    assert_eq!(number(&app, "SELECT state FROM addresses").await, 2);
    counters_match(&app).await;
}

#[tokio::test]
async fn an_orphaned_transfer_goes_after_a_day_and_the_kept_blocks() {
    let (app, token, node, _db, _) = setup().await;
    node.mine(now(), vec![]);
    scan(&app, CHAIN).await;
    let (_, body) = put(&app, "shop", &token, "ORDER").await;
    node.mine(now(), vec![native(1, &destination(&body, CHAIN), 5000)]);
    scan(&app, CHAIN).await;
    node.drop_from(2);
    node.mine(now(), vec![]);
    node.mine(now(), vec![]);
    scan(&app, CHAIN).await;
    run(&app, "UPDATE transfers SET orphaned_at=orphaned_at-90000").await;
    // A day old, but still within the kept blocks.
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 0);
    run(&app, "UPDATE chain_state SET next_height=next_height+2000").await;
    assert_eq!(lifecycle::delete_transfers(&app).await.unwrap(), 1);
    assert_eq!(
        number(&app, "SELECT open_transfers FROM addresses").await,
        0
    );
}

#[tokio::test]
async fn a_token_payment_that_moves_to_another_log_index_keeps_its_id() {
    let (app, token_, node, _db, _) = setup().await;
    node.mine(now(), vec![]);
    scan(&app, CHAIN).await;
    let (_, body) = put(&app, "shop", &token_, "ORDER").await;
    let address = destination(&body, CHAIN);
    node.mine(now(), vec![token(1, &address, 5000, 3)]);
    scan(&app, CHAIN).await;
    let (id, _) = transfer(&app).await;
    node.drop_from(2);
    node.mine(now(), vec![token(1, &address, 5000, 8)]);
    scan(&app, CHAIN).await;
    scan(&app, CHAIN).await;
    assert_eq!(transfer(&app).await, (id, "seen".into()));
    assert_eq!(number(&app, "SELECT event_index FROM transfers").await, 8);
    assert_eq!(
        number(&app, "SELECT open_transfers FROM addresses").await,
        1
    );
}

#[tokio::test]
async fn a_rewind_never_passes_the_oldest_kept_block() {
    let (app, _, node, _db, _) = setup().await;
    for _ in 0..4 {
        node.mine(now(), vec![]);
    }
    scan(&app, CHAIN).await;
    run(&app, "DELETE FROM chain_blocks WHERE height<4").await;
    node.drop_from(2);
    for _ in 0..3 {
        node.mine(now(), vec![]);
    }
    let chain = &app.config.chains[0];
    let rpc = scanner::rpc::Rpc::new(chain).unwrap();
    let error = scanner::scan(&app, chain, &rpc, &mut Default::default(), 10)
        .await
        .err()
        .expect("fails closed");
    assert!(error.to_string().contains("operator review"), "{error}");
    assert_eq!(number(&app, "SELECT next_height FROM chain_state").await, 5);
    // Nor does it continue without the parent's hash.
    run(&app, "DELETE FROM chain_blocks").await;
    let error = scanner::scan(&app, chain, &rpc, &mut Default::default(), 10)
        .await
        .err()
        .expect("fails closed");
    assert!(error.to_string().contains("no stored parent"), "{error}");
}
