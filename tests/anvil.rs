//! Opt-in end-to-end test on a fresh, automining Docker Anvil (chain 31337).
//! Set `PAYROOF_ANVIL_PORT` to its loopback port after deploying the shared factory
//! and building the Foundry artifacts. The test never loads Ethereum signing keys.
mod common;

use axum::http::{HeaderMap, StatusCode};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use common::*;
use payroof::{
    App,
    crypto::{create2::keccak, hex, webhook},
    scanner,
    time::now,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";
const FEE_BPS: u16 = 125;
const REFERENCE: &str = "ORDER-42";
const FEED: &str = "/v1/projects/shop/addresses";

struct Anvil {
    url: String,
    http: reqwest::Client,
}

impl Anvil {
    async fn connect() -> Self {
        let port = std::env::var("PAYROOF_ANVIL_PORT")
            .expect("set PAYROOF_ANVIL_PORT to the disposable local Anvil's port")
            .parse::<u16>()
            .expect("PAYROOF_ANVIL_PORT must be an integer port");
        assert_ne!(port, 0, "PAYROOF_ANVIL_PORT must be nonzero");
        let node = Self {
            url: format!("http://127.0.0.1:{port}"),
            // Payroof's RPC client disables proxies and redirects.
            http: scanner::rpc::client().unwrap(),
        };
        let version = node.rpc("web3_clientVersion", json!([])).await;
        assert!(
            text(&version).to_ascii_lowercase().starts_with("anvil/"),
            "expected a disposable Anvil, got {version}"
        );
        assert_eq!(quantity(&node.rpc("eth_chainId", json!([])).await), 31337);
        node
    }

    async fn rpc(&self, method: &str, params: Value) -> Value {
        let response: Value = self
            .http
            .post(&self.url)
            .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .unwrap_or_else(|error| panic!("{method}: {error}"))
            .json()
            .await
            .unwrap_or_else(|error| panic!("{method}: {error}"));
        assert_eq!(response["id"], 1, "{method}: {response}");
        assert!(response.get("error").is_none(), "{method}: {response}");
        response
            .get("result")
            .unwrap_or_else(|| panic!("{method}: {response}"))
            .clone()
    }

    async fn send(&self, tx: Value) -> Value {
        let hash = self.rpc("eth_sendTransaction", json!([tx])).await;
        let receipt = self.rpc("eth_getTransactionReceipt", json!([hash])).await;
        assert_eq!(receipt["status"], "0x1", "transaction {hash}: {receipt}");
        assert_eq!(receipt["transactionHash"], hash);
        assert!(quantity(&receipt["blockNumber"]) > 0);
        receipt
    }

    async fn call(&self, to: &str, data: String) -> Value {
        self.rpc("eth_call", json!([{"to":to,"data":data},"latest"]))
            .await
    }

    async fn code(&self, address: &str) -> Value {
        self.rpc("eth_getCode", json!([address, "latest"])).await
    }

    async fn balance(&self, asset: &str, address: &str) -> u128 {
        let result = if asset == ZERO_ADDRESS {
            self.rpc("eth_getBalance", json!([address, "latest"])).await
        } else {
            self.call(
                asset,
                calldata("balanceOf(address)", &address_word(address)),
            )
            .await
        };
        quantity(&result)
    }
}

fn text(value: &Value) -> &str {
    value
        .as_str()
        .unwrap_or_else(|| panic!("expected a string, got {value}"))
}

fn quantity(value: &Value) -> u128 {
    u128::from_str_radix(text(value).strip_prefix("0x").unwrap(), 16).unwrap()
}

fn address_word(address: &str) -> String {
    let bytes = hex::address(address).expect("invalid ABI address");
    format!("{:0>64}", ::hex::encode(bytes))
}

fn calldata(signature: &str, words: &str) -> String {
    format!("{}{words}", hex::encode(&keccak(signature.as_bytes())[..4]))
}

async fn register(app: &App, merchant: &str, namespace: &str) -> Value {
    // A cheap, correctly signed fixture challenge; project creation still verifies it.
    let challenge = altcha::create_challenge(altcha::CreateChallengeOptions {
        algorithm: "PBKDF2/SHA-256".into(),
        cost: 5000,
        counter: Some(0),
        key_prefix_length: Some(4),
        hmac_signature_secret: Some(app.altcha_key.to_string()),
        expires_at: Some(now() + 120),
        data: Some([("purpose".to_string(), json!("project"))].into()),
        ..Default::default()
    })
    .unwrap();
    let solution = altcha::solve_challenge(altcha::SolveChallengeOptions::new(&challenge))
        .unwrap()
        .unwrap();
    // RFC 8032 test vector's public key: the recovery private key is not needed.
    let public =
        hex::fixed::<32>("0xd75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a")
            .unwrap();
    let (status, project) = send(
        app,
        "POST",
        "/v1/projects",
        "",
        Some(json!({
            "project":"shop","mode":"create2",
            "recovery_key":{"algorithm":"ed25519","public_key":URL_SAFE_NO_PAD.encode(public)},
            "create2":{"merchant":merchant,"namespace":namespace},
            "altcha":altcha::Payload { challenge, solution }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{project}");
    project
}

async fn queued(app: &App, tx: &Value) -> Vec<Value> {
    sqlx::query_scalar::<_, String>(
        "SELECT e.payload_json FROM webhook_deliveries d
         JOIN transfer_events e ON e.id=d.event_id
         JOIN transfers t ON t.id=e.transfer_id
         WHERE t.transaction_id=? ORDER BY d.id",
    )
    .bind(text(&tx["transactionHash"]))
    .fetch_all(&app.db)
    .await
    .unwrap()
    .into_iter()
    .map(|payload| serde_json::from_str(&payload).unwrap())
    .collect()
}

type Deliveries = Arc<Mutex<Vec<(HeaderMap, String)>>>;

async fn receiver() -> (String, Deliveries) {
    let deliveries = Deliveries::default();
    let inbox = deliveries.clone();
    let router = axum::Router::new().fallback(move |headers: HeaderMap, body: String| {
        let inbox = inbox.clone();
        async move {
            inbox.lock().unwrap().push((headers, body));
            StatusCode::NO_CONTENT
        }
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/webhook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, deliveries)
}

async fn confirm(app: &App, anvil: &Anvil, receipt: &Value) -> Value {
    scan(app, CHAIN).await;
    let seen = queued(app, receipt).await;
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0]["event"], "seen");

    // With two confirmations, the transaction's block plus one more is enough.
    anvil.rpc("anvil_mine", json!(["0x1"])).await;
    scan(app, CHAIN).await;
    let events = queued(app, receipt).await;
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0], seen[0]);
    assert_eq!(events[1]["event"], "confirmed");
    assert_ne!(events[0]["id"], events[1]["id"]);
    let mut expected = seen[0].clone();
    expected["id"] = events[1]["id"].clone();
    expected["event"] = json!("confirmed");
    assert_eq!(events[1], expected, "only the event type and ID change");
    events[1].clone()
}

#[tokio::test]
#[ignore = "needs disposable local Anvil with the deterministic Payroof factory deployed"]
async fn create2_on_anvil() {
    let anvil = Anvil::connect().await;
    let vectors: Value = serde_json::from_str(include_str!("../contracts/vectors.json")).unwrap();
    let factory = text(&vectors["deployed_factory"]).to_ascii_lowercase();
    assert_ne!(anvil.code(&factory).await, "0x", "deploy the factory first");

    let accounts = anvil.rpc("eth_accounts", json!([])).await;
    assert!(
        accounts
            .as_array()
            .is_some_and(|accounts| accounts.len() >= 2),
        "need two unlocked Anvil accounts"
    );
    let payer = &text(&accounts[0]).to_ascii_lowercase()[..];
    let merchant = &text(&accounts[1]).to_ascii_lowercase()[..];
    assert_ne!(payer, merchant);
    assert_ne!(merchant, RECIPIENT);

    let artifact = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/contracts/out/Mocks.sol/Token.json"
    );
    let mock: Value = serde_json::from_slice(
        &std::fs::read(artifact)
            .expect("build contracts/out/Mocks.sol/Token.json with Forge first"),
    )
    .unwrap();
    // Append the ABI constructor argument Kind.Standard (enum value 0).
    let creation = format!("{}{:064x}", text(&mock["bytecode"]["object"]), 0);
    let deployed = anvil.send(json!({"from":payer,"data":creation})).await;
    let token = &text(&deployed["contractAddress"]).to_ascii_lowercase()[..];
    assert_ne!(anvil.code(token).await, "0x");

    let native_id = native_asset(CHAIN);
    let token_id = format!("{CHAIN}/erc20:{token}");
    let mut settings = settings();
    settings["chains"] = json!([chain(CHAIN, &anvil.url)]);
    settings["chains"][0]["assets"][1]["id"] = json!(token_id);
    settings["chains"][0]["create2_factory"] = json!(factory);
    settings["create2"] = json!({"fee_recipient":RECIPIENT,"default_fee_bps":FEE_BPS});
    let app = app(settings).await;

    let namespace = format!("0x{}", "91".repeat(32));
    let project = register(&app, merchant, &namespace).await;
    let key = text(&project["token"]);
    let (status, before_start) = put(&app, "shop", key, REFERENCE).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{before_start}");
    assert_eq!(before_start["error"], "chains_not_ready");
    scan(&app, CHAIN).await;
    let (status, allocated) = put(&app, "shop", key, REFERENCE).await;
    assert_eq!(status, StatusCode::CREATED, "{allocated}");
    let index = allocated["index"].as_u64().unwrap();
    let deposit = destination(&allocated, CHAIN);
    let (status, view) = get(&app, "/v1/projects/shop", key).await;
    assert_eq!(status, StatusCode::OK, "{view}");
    let terms = &view["create2"]["terms"][0];
    assert_eq!(terms["factory"], factory);
    assert_eq!(terms["merchant"], merchant);
    assert_eq!(terms["fee_recipient"], RECIPIENT);
    assert_eq!(terms["fee_bps"].as_u64(), Some(u64::from(FEE_BPS)));
    assert_eq!(view["create2"]["namespace"], namespace);
    let prefix = format!(
        "{}{}{:064x}{}",
        address_word(text(&terms["merchant"])),
        address_word(text(&terms["fee_recipient"])),
        FEE_BPS,
        &text(&view["create2"]["namespace"])[2..],
    );
    let lookup = calldata(
        "depositAddress((address,address,uint256),bytes32,uint256)",
        &format!("{prefix}{index:064x}"),
    );
    assert_eq!(
        anvil.call(&factory, lookup).await,
        format!("0x{}", address_word(&deposit))
    );
    assert_eq!(anvil.code(&deposit).await, "0x");

    let (url, deliveries) = receiver().await;
    let (status, webhook) = send(
        &app,
        "POST",
        "/v1/projects/shop/webhooks",
        key,
        Some(json!({"url":url,"events":["seen","confirmed"]})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{webhook}");

    let assert_payment = |event: Value, receipt: &Value, asset: &str, amount: u128| {
        assert_eq!(event["project"], "shop");
        assert_eq!(event["reference"], REFERENCE);
        assert_eq!(event["chain"], CHAIN);
        assert_eq!(event["asset"], asset);
        assert_eq!(event["index"], index);
        assert_eq!(event["address"], deposit);
        assert_eq!(event["from"], payer);
        assert_eq!(event["transaction"], receipt["transactionHash"]);
        assert_eq!(event["amount"], amount.to_string());
        assert_eq!(event["block"]["hash"], receipt["blockHash"]);
        assert_eq!(
            event["block"]["height"],
            quantity(&receipt["blockNumber"]).to_string()
        );
    };

    let native_amount = 1_000_000_079_u128;
    let token_amount = 10_001_u128;
    let mint = calldata(
        "mint(address,uint256)",
        &format!("{}{token_amount:064x}", address_word(payer)),
    );
    anvil
        .send(json!({"from":payer,"to":token,"data":mint}))
        .await;
    let transfer = calldata(
        "transfer(address,uint256)",
        &format!("{}{token_amount:064x}", address_word(&deposit)),
    );
    for (tx, asset, id, amount) in [
        (
            json!({"from":payer,"to":deposit,"value":format!("0x{native_amount:x}")}),
            ZERO_ADDRESS,
            native_id.as_str(),
            native_amount,
        ),
        (
            json!({"from":payer,"to":token,"data":transfer}),
            token,
            token_id.as_str(),
            token_amount,
        ),
    ] {
        let receipt = anvil.send(tx).await;
        assert_eq!(anvil.balance(asset, &deposit).await, amount);
        assert_eq!(anvil.code(&deposit).await, "0x");
        assert_payment(confirm(&app, &anvil, &receipt).await, &receipt, id, amount);
    }
    let (status, feed) = get(&app, FEED, key).await;
    assert_eq!(status, StatusCode::OK, "{feed}");
    assert_eq!(feed["items"], json!([{"chain":CHAIN,"index":index}]));
    let cursor = text(&feed["next"]);

    // The native sweep deploys the deposit. The token sweep uses the same contract.
    for (asset, amount) in [(ZERO_ADDRESS, native_amount), (token, token_amount)] {
        let merchant_before = anvil.balance(asset, merchant).await;
        let fee_before = anvil.balance(asset, RECIPIENT).await;
        let sweep = calldata(
            "sweep((address,address,uint256),bytes32,address,uint256[])",
            // Six head words (including the array offset), then its length and index.
            &format!(
                "{prefix}{}{:064x}{:064x}{index:064x}",
                address_word(asset),
                6 * 32,
                1
            ),
        );
        // Estimating only top-level success could underfund a sweep: the factory catches failures.
        let receipt = anvil
            .send(json!({"from":merchant,"to":factory,"data":sweep,"gas":"0xf4240"}))
            .await;
        assert_ne!(anvil.code(&deposit).await, "0x");
        assert_eq!(anvil.balance(asset, &deposit).await, 0);
        let fee = amount * u128::from(FEE_BPS) / 10_000;
        assert_eq!(anvil.balance(asset, RECIPIENT).await, fee_before + fee);
        let gas = if asset == ZERO_ADDRESS {
            quantity(&receipt["gasUsed"]) * quantity(&receipt["effectiveGasPrice"])
        } else {
            0
        };
        assert_eq!(
            anvil.balance(asset, merchant).await + gas,
            merchant_before + amount - fee
        );
    }

    let later = 70_001_u128;
    let receipt = anvil
        .send(json!({"from":payer,"to":deposit,"value":format!("0x{later:x}")}))
        .await;
    assert_eq!(anvil.balance(ZERO_ADDRESS, &deposit).await, later);
    assert_payment(
        confirm(&app, &anvil, &receipt).await,
        &receipt,
        &native_id,
        later,
    );
    let (status, page) = get(&app, &format!("{FEED}?cursor={cursor}"), key).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(
        page["items"],
        json!([]),
        "repeat payments do not re-add the address"
    );
    assert_eq!(number(&app, "SELECT COUNT(*) FROM transfers").await, 3);
    assert_eq!(
        number(&app, "SELECT COUNT(*) FROM webhook_deliveries").await,
        6
    );
    let secret = webhook::decode_webhook_secret(text(&webhook["secret"])).unwrap();
    payroof::delivery::tick(&app).await.unwrap();
    assert_eq!(
        number(
            &app,
            "SELECT COUNT(*) FROM webhook_deliveries WHERE sent_at IS NOT NULL"
        )
        .await,
        6
    );
    let deliveries = deliveries.lock().unwrap();
    assert_eq!(deliveries.len(), 6);
    let mut seen = std::collections::BTreeSet::new();
    for (headers, body) in deliveries.iter() {
        let timestamp = headers["payroof-timestamp"]
            .to_str()
            .unwrap()
            .parse()
            .unwrap();
        let signature = headers["payroof-signature"].to_str().unwrap();
        webhook::verify_webhook(&secret, timestamp, body.as_bytes(), signature, now()).unwrap();
        let event: Value = serde_json::from_str(body).unwrap();
        assert_eq!(headers["payroof-id"].to_str().unwrap(), text(&event["id"]));
        let transfer = text(&event["transfer"]);
        match text(&event["event"]) {
            "seen" => assert!(seen.insert(transfer.to_owned())),
            "confirmed" => assert!(seen.remove(transfer)),
            unexpected => panic!("unexpected webhook: {unexpected}"),
        }
    }
    assert!(seen.is_empty());
}
