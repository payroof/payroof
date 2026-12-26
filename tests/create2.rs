//! Deposit contracts: the shared vectors, immutable terms, factories and new chains.
mod common;
use axum::http::StatusCode;
use common::*;
use payroof::{
    crypto::{create2, hex},
    records,
    time::now,
};
use serde_json::{Value, json};

#[test]
fn addresses_match_the_shared_vectors() {
    let vectors: Value = serde_json::from_str(include_str!("../contracts/vectors.json")).unwrap();
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    assert_eq!(
        text(&vectors["deployed_factory"]).to_ascii_lowercase(),
        FACTORY
    );
    let runtime = ::hex::decode(create2::factory_runtime().strip_prefix("0x").unwrap()).unwrap();
    assert!(!runtime.is_empty());
    assert_eq!(
        hex::encode(&create2::keccak(&runtime)),
        text(&vectors["factory_runtime_hash"])
    );
    assert_eq!(
        hex::encode(&create2::deposit_code_hash()),
        text(&vectors["deposit_code_hash"])
    );
    let factory = hex::address(&text(&vectors["factory"])).unwrap();
    let list = vectors["vectors"].as_array().unwrap();
    assert!(list.len() >= 8);
    for v in list {
        let merchant = hex::address(&text(&v["merchant"])).unwrap();
        let recipient = hex::address(&text(&v["fee_recipient"])).filter(|r| *r != [0; 20]);
        let bps = u16::try_from(v["fee_bps"].as_u64().unwrap()).unwrap();
        let namespace = hex::fixed::<32>(&text(&v["namespace"])).unwrap();
        let index = u32::try_from(v["index"].as_u64().unwrap()).unwrap();
        let init = create2::init_code_hash(&merchant, recipient.as_ref(), bps);
        assert_eq!(
            hex::encode(&create2::salt(&namespace, index)),
            text(&v["salt"])
        );
        assert_eq!(hex::encode(&init), text(&v["init_code_hash"]));
        assert_eq!(
            create2::address(&factory, &init, &namespace, index),
            hex::address(&text(&v["address"])).unwrap()
        );
    }
}

#[test]
fn every_supported_chain_has_a_receipt_for_the_pinned_factory() {
    let manifest: Value =
        serde_json::from_str(include_str!("../contracts/deployments.json")).unwrap();
    let config = payroof::config::Config::load("config/payroof.example.toml").unwrap();
    let chains = manifest["chains"].as_object().unwrap();
    assert_eq!(chains.len(), config.chains.len());
    let factory = hex::address(manifest["factory"].as_str().unwrap()).unwrap();
    assert_eq!(hex::encode(&factory), FACTORY);
    assert_ne!(
        hex::address(manifest["deployer"].as_str().unwrap()).unwrap(),
        [0; 20]
    );

    // Recompute the deployment independently from the actual factory creation artifact.
    let creation = include_str!("../contracts/factory.creation.hex").trim();
    let mut input = vec![0xff];
    input.extend(hex::address("0x4e59b44847b379578588920ca78fbf26c0b4956c").unwrap());
    input.extend(create2::keccak(b"payroof.factory.v1"));
    input.extend(create2::keccak(
        &::hex::decode(creation.strip_prefix("0x").unwrap()).unwrap(),
    ));
    assert_eq!(create2::keccak(&input)[12..], factory);

    let mut transactions = std::collections::BTreeSet::new();
    for chain in &config.chains {
        let id = chain.id.strip_prefix("eip155:").unwrap();
        let receipt = &chains[id];
        assert!(receipt["block"].as_u64().unwrap() > 0);
        for field in ["block_hash", "transaction"] {
            let hash = hex::fixed::<32>(receipt[field].as_str().unwrap()).unwrap();
            assert_ne!(hash, [0; 32]);
            if field == "transaction" {
                assert!(transactions.insert(hash), "duplicate deployment: {id}");
            }
        }
        assert!(
            receipt["fee_wei"]
                .as_str()
                .unwrap()
                .parse::<u128>()
                .unwrap()
                > 0
        );
    }
}

fn with_factory(mut chain: Value, factory: &str) -> Value {
    chain["create2_factory"] = json!(factory);
    chain
}

/// The deposit address the Wallet would compute from the published terms.
fn computed(view: &Value, chain: &str, index: u32) -> String {
    let terms = &view["create2"]["terms"];
    let range = terms
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["chain"] == chain && t["from_index"].as_u64().unwrap() <= u64::from(index))
        .max_by_key(|t| t["from_index"].as_u64())
        .unwrap();
    let text = |v: &Value| v.as_str().unwrap().to_owned();
    hex::encode(&create2::address(
        &hex::address(&text(&range["factory"])).unwrap(),
        &hex::fixed(&text(&range["init_code_hash"])).unwrap(),
        &hex::fixed(&text(&view["create2"]["namespace"])).unwrap(),
        index,
    ))
}

async fn view(app: &payroof::App, token: &str) -> Value {
    let (status, view) = get(app, "/v1/projects/shop", token).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    view
}

/// The same database under another configuration, as after a restart.
async fn restart(
    app: payroof::App,
    settings: Value,
    db: &Database,
) -> anyhow::Result<payroof::App> {
    app.db.close().await;
    open(settings, Some(&db.0)).await
}

#[tokio::test]
async fn a_new_fee_opens_a_range_and_old_addresses_keep_their_terms() {
    let db = Database::new();
    let mut settings = settings();
    settings["chains"] = json!([with_factory(chain(CHAIN, "http://127.0.0.1:1"), FACTORY)]);
    let app = open(settings.clone(), Some(&db.0)).await.unwrap();
    ready(&app).await;
    let token = create2(&app, "shop", 7).await;
    assert_eq!(view(&app, &token).await["create2"]["terms"], json!([]));
    let (_, first) = put(&app, "shop", &token, "A").await;
    let current = view(&app, &token).await;
    assert_eq!(destination(&first, CHAIN), computed(&current, CHAIN, 0));
    assert_eq!(current["create2"]["terms"][0]["fee_recipient"], Value::Null);
    assert_eq!(current["create2"]["merchant"], MERCHANT);

    settings["create2"] = json!({"fee_recipient":RECIPIENT,"default_fee_bps":100});
    let app = restart(app, settings.clone(), &db).await.unwrap();
    ready(&app).await;
    // A repeat never opens a range.
    assert_eq!(
        put(&app, "shop", &token, "A").await.1["destinations"],
        first["destinations"]
    );
    assert_eq!(
        view(&app, &token).await["create2"]["terms"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (_, second) = put(&app, "shop", &token, "B").await;
    let current = view(&app, &token).await;
    let terms = current["create2"]["terms"].as_array().unwrap();
    assert_eq!(terms.len(), 2);
    assert_eq!(terms[1]["from_index"], 1);
    assert_eq!(terms[1]["fee_bps"], 100);
    assert_eq!(terms[1]["fee_recipient"], RECIPIENT);
    assert_eq!(destination(&second, CHAIN), computed(&current, CHAIN, 1));
    put(&app, "shop", &token, "C").await;
    assert_eq!(
        view(&app, &token).await["create2"]["terms"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A project's own fee wins over the default.
    settings["projects"] = json!({"prj_7":{"fee_bps":0}});
    let app = restart(app, settings, &db).await.unwrap();
    ready(&app).await;
    put(&app, "shop", &token, "D").await;
    let current = view(&app, &token).await;
    let terms = current["create2"]["terms"].as_array().unwrap();
    assert_eq!(
        (
            terms.len(),
            terms[2]["from_index"].as_i64(),
            terms[2]["fee_bps"].as_i64()
        ),
        (3, Some(3), Some(0))
    );
    assert!(
        sqlx::query("UPDATE create2_terms SET fee_bps=0")
            .execute(&app.db)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn the_getter_and_cached_address_alone_cannot_authorize_new_deposits() {
    let node = Node::start(31337).await;
    node.mine(now(), vec![]);
    let db = Database::new();
    let mut settings = settings();
    settings["chains"] = json!([with_factory(chain(CHAIN, &node.url), FACTORY)]);
    let app = open(settings.clone(), Some(&db.0)).await.unwrap();
    let token = create2(&app, "shop", 7).await;
    scan(&app, CHAIN).await;
    let (status, first) = put(&app, "shop", &token, "A").await;
    assert_eq!(status, StatusCode::CREATED);

    let app = restart(app, settings, &db).await.unwrap();
    assert_eq!(
        put(&app, "shop", &token, "B").await.1["error"],
        "chains_not_ready"
    );
    // A wrong runtime still returning the expected hash must not authorize new terms.
    node.chain.lock().unwrap().factory_code = Some("0x6000".into());
    node.mine(now(), vec![native(4, &destination(&first, CHAIN), 5000)]);
    scan(&app, CHAIN).await;
    assert_eq!(
        put(&app, "shop", &token, "B").await.1["error"],
        "chains_not_ready"
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM transfers").await, 1);
    node.chain.lock().unwrap().factory_code = None;
    scan(&app, CHAIN).await;
    assert_eq!(put(&app, "shop", &token, "B").await.1["index"], 1);

    // Losing the deployment on a running chain revokes it too.
    node.chain.lock().unwrap().factories.clear();
    scan(&app, CHAIN).await;
    assert_eq!(
        put(&app, "shop", &token, "C").await.1["error"],
        "chains_not_ready"
    );
}

#[tokio::test]
async fn a_changed_factory_is_used_only_once_verified_and_cannot_be_removed() {
    let node = Node::start(31337).await;
    node.mine(now(), vec![]);
    let db = Database::new();
    let mut settings = settings();
    settings["chains"] = json!([with_factory(chain(CHAIN, &node.url), FACTORY)]);
    let app = open(settings.clone(), Some(&db.0)).await.unwrap();
    let token = create2(&app, "shop", 7).await;
    assert_eq!(
        put(&app, "shop", &token, "A").await.1["error"],
        "chains_not_ready"
    );
    scan(&app, CHAIN).await;
    let (_, first) = put(&app, "shop", &token, "A").await;

    // The new factory has no code yet: the old one stays in use and scanning goes on.
    settings["chains"][0]["create2_factory"] = json!(FACTORY_2);
    let app = restart(app, settings.clone(), &db).await.unwrap();
    node.mine(now(), vec![]);
    scan(&app, CHAIN).await;
    put(&app, "shop", &token, "B").await;
    assert_eq!(
        view(&app, &token).await["create2"]["terms"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    node.chain
        .lock()
        .unwrap()
        .factories
        .insert(FACTORY_2.into());
    scan(&app, CHAIN).await;
    assert_eq!(
        number(&app, "SELECT backfilled FROM chain_state").await,
        1,
        "no backfill"
    );
    assert_eq!(
        put(&app, "shop", &token, "A").await.1["destinations"],
        first["destinations"]
    );
    put(&app, "shop", &token, "C").await;
    let current = view(&app, &token).await;
    assert_eq!(current["create2"]["terms"][1]["factory"], FACTORY_2);
    assert_eq!(current["create2"]["terms"][1]["from_index"], 2);

    settings["chains"][0]
        .as_object_mut()
        .unwrap()
        .remove("create2_factory");
    let error = restart(app, settings.clone(), &db).await.err().unwrap();
    assert!(error.to_string().contains("cannot be removed"), "{error}");
    // Removing the whole chain is allowed.
    settings["chains"] = json!([chain(OTHER_CHAIN, "http://127.0.0.1:1")]);
    assert!(open(settings, Some(&db.0)).await.is_ok());
}

#[tokio::test]
async fn an_added_chain_saves_its_height_first_and_backfills_across_restarts() {
    let first = Node::start(31337).await;
    let second = Node::start(31338).await;
    first.mine(now(), vec![]);
    second.mine(now(), vec![]);
    let db = Database::new();
    let mut settings = settings();
    settings["chains"] = json!([with_factory(chain(CHAIN, &first.url), FACTORY)]);
    let app = open(settings.clone(), Some(&db.0)).await.unwrap();
    scan(&app, CHAIN).await;
    let token = create2(&app, "shop", 7).await;
    let plain = bip32(&app, "plain", 8).await;
    let (_, before) = put(&app, "shop", &token, "OLD").await;
    put(&app, "plain", &plain, "OLD").await;
    // More records than one backfill batch.
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?1)
         INSERT INTO addresses(project_id,address_index,reference,watch_until)
         SELECT 1,i,'r'||i,9999999999 FROM n",
    )
    .bind(records::BACKFILL_BATCH + 200)
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query("UPDATE projects SET next_address_index=? WHERE id=1")
        .bind(records::BACKFILL_BATCH + 201)
        .execute(&app.db)
        .await
        .unwrap();

    // A different factory per chain, so the chains' addresses differ.
    settings["chains"]
        .as_array_mut()
        .unwrap()
        .push(with_factory(chain(OTHER_CHAIN, &second.url), FACTORY_2));
    second
        .chain
        .lock()
        .unwrap()
        .factories
        .insert(FACTORY_2.into());
    let app = restart(app, settings.clone(), &db).await.unwrap();
    scan(&app, CHAIN).await;
    // Not offered before its height is saved.
    let (_, early) = put(&app, "shop", &token, "OLD").await;
    assert_eq!(early["destinations"], before["destinations"]);

    let other = &app.config.chains[1];
    let rpc = payroof::scanner::rpc::Rpc::new(other).unwrap();
    let mut state = payroof::scanner::ScanState::default();
    let done = payroof::scanner::start(&app, other, &rpc, &mut state)
        .await
        .unwrap();
    assert!(!done, "one batch is not all");
    assert_eq!(
        number(&app, "SELECT next_height FROM chain_state WHERE id=2").await,
        1
    );
    let cursor = number(&app, "SELECT backfill_next FROM chain_state WHERE id=2").await;
    assert_eq!(cursor, records::BACKFILL_BATCH);

    // PUT during the backfill: new and existing records get the chain at once.
    let (_, old) = put(&app, "shop", &token, "OLD").await;
    let (_, new) = put(&app, "shop", &token, "NEW").await;
    let current = view(&app, &token).await;
    assert_eq!(destination(&old, CHAIN), destination(&before, CHAIN));
    assert_eq!(
        destination(&old, OTHER_CHAIN),
        computed(&current, OTHER_CHAIN, 0)
    );
    assert_ne!(destination(&old, OTHER_CHAIN), destination(&old, CHAIN));
    assert_eq!(new["destinations"].as_array().unwrap().len(), 2);

    // Restarted half way: it resumes from the cursor and finishes.
    let app = restart(app, settings.clone(), &db).await.unwrap();
    assert_eq!(
        number(&app, "SELECT backfill_next FROM chain_state WHERE id=2").await,
        cursor
    );
    scan(&app, OTHER_CHAIN).await;
    assert_eq!(
        number(&app, "SELECT backfilled FROM chain_state WHERE id=2").await,
        1
    );
    // Every record on the new chain; the inserted ones were never watched on the first one.
    let missing = "SELECT (SELECT 2*COUNT(*) FROM addresses WHERE project_id=1)
                        + (SELECT COUNT(*) FROM addresses WHERE project_id=2)
                        - (SELECT COUNT(*) FROM watched)";
    assert_eq!(number(&app, missing).await, records::BACKFILL_BATCH + 200);

    // A removed chain is completed again when it returns.
    let both = settings.clone();
    settings["chains"] = json!([both["chains"][0]]);
    let app = restart(app, settings, &db).await.unwrap();
    assert_eq!(
        number(&app, "SELECT backfilled FROM chain_state WHERE id=2").await,
        0
    );
    // As if a record had appeared without the chain.
    let added = hex::address(&destination(&old, OTHER_CHAIN)).unwrap();
    sqlx::query("DELETE FROM watched WHERE address=?")
        .bind(&added[..])
        .execute(&app.db)
        .await
        .unwrap();
    let app = restart(app, both, &db).await.unwrap();
    scan(&app, OTHER_CHAIN).await;
    assert_eq!(
        number(&app, "SELECT COUNT(*) FROM watched WHERE record_id=1").await,
        2
    );
}

#[tokio::test]
async fn a_first_factory_pauses_the_chain_for_a_backfill() {
    let first = Node::start(31337).await;
    first.mine(now(), vec![]);
    let node = Node::start(31338).await;
    node.mine(now(), vec![]);
    let db = Database::new();
    let mut settings = settings();
    settings["chains"] = json!([
        with_factory(chain(CHAIN, &first.url), FACTORY),
        chain(OTHER_CHAIN, &node.url)
    ]);
    let app = open(settings.clone(), Some(&db.0)).await.unwrap();
    ready(&app).await;
    let token = create2(&app, "shop", 7).await;
    let (_, before) = put(&app, "shop", &token, "A").await;
    assert_eq!(before["destinations"].as_array().unwrap().len(), 1);

    settings["chains"][1]["create2_factory"] = json!(FACTORY);
    let app = restart(app, settings, &db).await.unwrap();
    scan(&app, CHAIN).await;
    scan(&app, OTHER_CHAIN).await;
    let (_, after) = put(&app, "shop", &token, "A").await;
    assert_eq!(after["destinations"].as_array().unwrap().len(), 2);
    assert_eq!(
        destination(&after, OTHER_CHAIN),
        destination(&after, CHAIN),
        "one factory, merchant and fee give one address, watched once"
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM watched").await, 1);
}

#[tokio::test]
async fn a_hit_with_the_address_of_another_chain_is_ignored() {
    let first = Node::start(31337).await;
    let second = Node::start(31338).await;
    first.mine(now(), vec![]);
    second.mine(now(), vec![]);
    let mut settings = settings();
    settings["chains"] = json!([
        with_factory(chain(CHAIN, &first.url), FACTORY),
        with_factory(chain(OTHER_CHAIN, &second.url), FACTORY_2)
    ]);
    let app = app(settings).await;
    second
        .chain
        .lock()
        .unwrap()
        .factories
        .insert(FACTORY_2.into());
    scan(&app, CHAIN).await;
    scan(&app, OTHER_CHAIN).await;
    let token = create2(&app, "shop", 7).await;
    let (_, body) = put(&app, "shop", &token, "A").await;

    second.mine(now(), vec![native(1, &destination(&body, CHAIN), 5000)]);
    scan(&app, OTHER_CHAIN).await;
    assert_eq!(number(&app, "SELECT COUNT(*) FROM transfers").await, 0);
    second.mine(
        now(),
        vec![native(2, &destination(&body, OTHER_CHAIN), 5000)],
    );
    scan(&app, OTHER_CHAIN).await;
    assert_eq!(number(&app, "SELECT COUNT(*) FROM transfers").await, 1);
}

#[tokio::test]
async fn deletion_removes_the_addresses_of_every_chain() {
    let mut settings = settings();
    settings["chains"] = json!([
        with_factory(chain(CHAIN, "http://127.0.0.1:1"), FACTORY),
        with_factory(chain(OTHER_CHAIN, "http://127.0.0.1:1"), FACTORY_2)
    ]);
    let app = app(settings).await;
    ready(&app).await;
    let token = create2(&app, "shop", 7).await;
    put(&app, "shop", &token, "A").await;
    assert_eq!(number(&app, "SELECT COUNT(*) FROM watched").await, 2);
    run(&app, "UPDATE addresses SET watch_until=1").await;
    run(&app, "UPDATE chain_state SET final_time=2").await;
    payroof::maintenance::lifecycle::expire(&app).await.unwrap();
    assert_eq!(
        payroof::maintenance::lifecycle::delete_expired(&app)
            .await
            .unwrap(),
        1
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM watched").await, 0);
}

#[tokio::test]
async fn project_settings_must_match_the_database() {
    let db = Database::new();
    let app = open(settings(), Some(&db.0)).await.unwrap();
    bip32(&app, "shop", 1).await;
    for (projects, expected) in [
        (json!({"prj_none":{"trusted":true}}), "prj_none"),
        (json!({"prj_1":{"fee_bps":0}}), "create2 projects only"),
    ] {
        let mut changed = settings();
        changed["projects"] = projects;
        let error = open(changed, Some(&db.0)).await.err().unwrap();
        assert!(error.to_string().contains(expected), "{error}");
    }
    let mut changed = settings();
    changed["projects"] = json!({"prj_1":{"trusted":true,"unpaid_quota":5}});
    assert!(open(changed, Some(&db.0)).await.is_ok());
}
