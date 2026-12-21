//! Deterministic RPC-backed scanner tests: no Anvil or external network required.
use axum::{Json, Router, extract::State as RpcState, routing::post};
use payroof::{App, State, config::Config, scanner};
use serde_json::{Value, json};
use sqlx::Row;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
};
use tower::ServiceExt;
use zeroize::Zeroizing;

const CHAIN: &str = "eip155:31337";
const NATIVE: &str = "eip155:31337/slip44:60";
const TOKEN: &str = "0x1111111111111111111111111111111111111111";
const OTHER_TOKEN: &str = "0x2222222222222222222222222222222222222222";
const ADDRESS: &str = "0x3333333333333333333333333333333333333333";
const PAYER: &str = "0x00000000000000000000000000000000000000aa";
const ZERO_ADDRESS: &str = "0x0000000000000000000000000000000000000000";
const TOPIC: &str = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";
// Larger than both u64 and JavaScript's exact integer range.
const AMOUNT_HEX: &str = "0x10000000000000001";
const AMOUNT: &str = "18446744073709551617";
fn token_asset() -> String {
    format!("{CHAIN}/erc20:{TOKEN}")
}
fn hash(n: u64) -> String {
    format!("0x{n:064x}")
}
fn block(n: u64, hash_id: u64, parent: u64, transactions: Vec<Value>) -> Value {
    json!({"number":format!("0x{n:x}"),"hash":hash(hash_id),"parentHash":hash(parent),"transactions":transactions})
}
fn native(tx: u64) -> Value {
    json!({"hash":hash(tx),"from":PAYER,"to":ADDRESS,"value":AMOUNT_HEX})
}
fn log(tx: u64, block_id: u64, contract: &str) -> Value {
    json!({"address":contract,"blockHash":hash(block_id),"transactionHash":hash(tx),"logIndex":"0x0","removed":false,"topics":[TOPIC,hash(0),format!("0x{}{}", "0".repeat(24), &ADDRESS[2..])],"data":format!("0x{:0>64}",&AMOUNT_HEX[2..])})
}
struct RpcData {
    chain_id: u64,
    head: u64,
    blocks: BTreeMap<u64, Value>,
    receipts: BTreeMap<String, Value>,
    logs: Vec<Value>,
    calls: Vec<Value>,
    canonical_override: Option<String>,
    ignore_log_filters: bool,
    /// Widest `fromBlock..toBlock` range a node accepts (a provider's limit), if any.
    max_log_range: Option<u64>,
}
struct FakeRpc {
    data: Arc<Mutex<RpcData>>,
    url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for FakeRpc {
    fn drop(&mut self) {
        self.task.abort();
    }
}
impl FakeRpc {
    async fn start() -> Self {
        let data = Arc::new(Mutex::new(RpcData {
            chain_id: 31337,
            head: 1,
            blocks: BTreeMap::from([
                (1, block(1, 1, 0, vec![native(100)])),
                (2, block(2, 2, 1, vec![])),
            ]),
            receipts: BTreeMap::from([(hash(100), json!({"status":"0x1","blockHash":hash(1)}))]),
            logs: vec![log(200, 1, TOKEN)],
            calls: vec![],
            canonical_override: None,
            ignore_log_filters: false,
            max_log_range: None,
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/", post(reply))
            .with_state(data.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { data, url, task }
    }
}
async fn reply(
    RpcState(data): RpcState<Arc<Mutex<RpcData>>>,
    Json(request): Json<Value>,
) -> Json<Value> {
    let mut data = data.lock().unwrap();
    data.calls.push(request.clone());
    let result = match request["method"].as_str().unwrap() {
        "eth_chainId" => json!(format!("0x{:x}", data.chain_id)),
        "eth_blockNumber" => json!(format!("0x{:x}", data.head)),
        "eth_getBlockByNumber" => {
            let height = u64::from_str_radix(
                request["params"][0]
                    .as_str()
                    .unwrap()
                    .trim_start_matches("0x"),
                16,
            )
            .unwrap();
            let mut b = data.blocks.get(&height).cloned().unwrap_or(Value::Null);
            if request["params"][1] == false
                && let Some(h) = &data.canonical_override
            {
                b["hash"] = json!(h);
            }
            b
        }
        "eth_getTransactionReceipt" => data
            .receipts
            .get(request["params"][0].as_str().unwrap())
            .cloned()
            .unwrap_or(Value::Null),
        "eth_getLogs" => {
            let filter = &request["params"][0];
            if filter.get("fromBlock").is_some() {
                let number = |v: &Value| {
                    u64::from_str_radix(v.as_str().unwrap().trim_start_matches("0x"), 16).unwrap()
                };
                let (from, to) = (number(&filter["fromBlock"]), number(&filter["toBlock"]));
                if data.max_log_range.is_some_and(|max| to - from + 1 > max) {
                    return Json(json!({"jsonrpc":"2.0","id":request["id"],"error":
                        {"code":-32005,"message":"query returned more than 10000 results"}}));
                }
                let logs: Vec<&Value> = data
                    .logs
                    .iter()
                    .filter(|l| {
                        l["address"] == filter["address"]
                            && l["topics"][0] == filter["topics"][0]
                            && l.get("blockNumber")
                                .is_some_and(|n| (from..=to).contains(&number(n)))
                    })
                    .collect();
                return Json(json!({"jsonrpc":"2.0","id":request["id"],"result":logs}));
            }
            // Model node-side contract/topic filtering, including unrelated token logs.
            json!(
                data.logs
                    .iter()
                    .filter(|l| data.ignore_log_filters
                        || (l["address"] == filter["address"]
                            && l["blockHash"] == filter["blockHash"]
                            && l["topics"][0] == filter["topics"][0]))
                    .collect::<Vec<_>>()
            )
        }
        method => panic!("unexpected RPC method: {method}"),
    };
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
}
async fn app(rpc: &FakeRpc, database: Option<&std::path::Path>) -> App {
    let options = match database {
        Some(path) => sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true),
        None => "sqlite::memory:".parse().unwrap(),
    }
    .foreign_keys(true);
    let db = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    let mut config: Config = toml::from_str(include_str!("../config/payroof.local.toml")).unwrap();
    config.chains = vec![
        serde_json::from_value(
            json!({"id":CHAIN,"name":"Test chain","rpc":rpc.url,"confirmations":2,"start_height":1,"assets":[
                {"id":NATIVE,"kind":"native","symbol":"ETH","decimals":18},
                {"id":token_asset(),"kind":"erc20","symbol":"TEST","decimals":18}
            ]}),
        )
        .unwrap(),
    ];
    Arc::new(State {
        db,
        config,
        cursor_key: Zeroizing::new([1; 32]),
        master: Zeroizing::new([2; 32]),
        altcha_key: Zeroizing::new("3".repeat(64)),
        draining: Default::default(),
    })
}
async fn seed(app: &App) {
    sqlx::query(
        "INSERT INTO projects(id,project,recovery_public_key,created_at) VALUES(1,'main',?,0)",
    )
    .bind(vec![1u8; 32])
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO receive_mappings(id,project_id,reference,address_index,address,created_at) VALUES(1,1,'order',0,?,0)").bind(ADDRESS).execute(&app.db).await.unwrap();
    sqlx::query("INSERT INTO chain_state(chain,next_height) VALUES(?,1)")
        .bind(CHAIN)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at) VALUES('wh_test',1,'http://127.0.0.1:1','[\"seen\",\"confirmed\"]','unused',0)").execute(&app.db).await.unwrap();
}
async fn step(app: &App) -> anyhow::Result<()> {
    // A fresh state and a one-block batch: every call re-verifies and scans one block.
    let rpc = scanner::rpc::Rpc::new(&app.config.chains[0])?;
    scanner::scan(
        app,
        &app.config.chains[0],
        &rpc,
        &mut scanner::ScanState::default(),
        1,
    )
    .await
    .map(|_| ())
}
async fn count(app: &App, table: &str) -> i64 {
    let query = match table {
        "transfers" => "SELECT COUNT(*) FROM transfers",
        "transfer_events" => "SELECT COUNT(*) FROM transfer_events",
        "webhook_deliveries" => "SELECT COUNT(*) FROM webhook_deliveries",
        "chain_blocks" => "SELECT COUNT(*) FROM chain_blocks",
        _ => panic!("unsupported test table"),
    };
    sqlx::query_scalar(query).fetch_one(&app.db).await.unwrap()
}
async fn next(app: &App) -> i64 {
    sqlx::query_scalar("SELECT next_height FROM chain_state")
        .fetch_one(&app.db)
        .await
        .unwrap()
}
async fn states(app: &App) -> Vec<String> {
    sqlx::query_scalar("SELECT state FROM transfers ORDER BY asset")
        .fetch_all(&app.db)
        .await
        .unwrap()
}
async fn sequence(app: &App) -> Option<i64> {
    sqlx::query_scalar("SELECT confirmed_sequence FROM receive_mappings WHERE id=1")
        .fetch_one(&app.db)
        .await
        .unwrap()
}
async fn ready(app: &App) -> axum::http::StatusCode {
    payroof::http::router(app.clone())
        .oneshot(
            axum::http::Request::builder()
                .uri("/readyz")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .status()
}
struct Workers(Vec<tokio::task::JoinHandle<()>>);
impl Drop for Workers {
    fn drop(&mut self) {
        for task in &self.0 {
            task.abort();
        }
    }
}
async fn assert_worker_unready(app: &App) {
    // Exercise the real worker error-to-health path, not fabricated health rows.
    let _workers = Workers(payroof::workers::start(app.clone()));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let failed: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM worker_state WHERE name=? AND healthy=0)",
            )
            .bind(format!("scanner:{CHAIN}"))
            .fetch_one(&app.db)
            .await
            .unwrap();
            if failed {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("scanner must report failure promptly");
    assert_eq!(
        ready(app).await,
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT healthy FROM chain_state")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn native_and_erc20_seen_confirmed_exact_strings_and_duplicate_observations() {
    let rpc = FakeRpc::start().await;
    // Repeated RPC entries must not duplicate transfers, events, or outbox records.
    {
        let mut data = rpc.data.lock().unwrap();
        data.blocks.get_mut(&1).unwrap()["transactions"] = json!([native(100), native(100)]);
        data.logs.push(log(200, 1, TOKEN));
        data.head = 100; // Unscanned head must not confer finality.
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    assert_eq!(
        ready(&app).await,
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["seen", "seen"]);
    assert_eq!(count(&app, "transfers").await, 2);
    assert_eq!(count(&app, "transfer_events").await, 2);
    assert_eq!(count(&app, "webhook_deliveries").await, 2);
    assert_eq!(sequence(&app).await, None);
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["confirmed", "confirmed"]);
    assert_eq!(sequence(&app).await, Some(1));
    rpc.data.lock().unwrap().head = 2;
    step(&app).await.unwrap();
    step(&app).await.unwrap();
    assert_eq!(count(&app, "transfers").await, 2);
    assert_eq!(count(&app, "transfer_events").await, 4);
    assert_eq!(count(&app, "webhook_deliveries").await, 4);
    for row in sqlx::query("SELECT amount,event_index,asset FROM transfers")
        .fetch_all(&app.db)
        .await
        .unwrap()
    {
        assert_eq!(row.get::<String, _>("amount"), AMOUNT);
        assert_eq!(
            row.get::<i64, _>("event_index"),
            if row.get::<String, _>("asset") == NATIVE {
                -1
            } else {
                0
            }
        );
    }
    for payload in sqlx::query_scalar::<_, String>("SELECT payload_json FROM transfer_events")
        .fetch_all(&app.db)
        .await
        .unwrap()
    {
        let payload: Value = serde_json::from_str(&payload).unwrap();
        assert!(payload["transfer"].as_str().is_some_and(|t| !t.is_empty()));
        assert_eq!(payload["amount"], json!(AMOUNT));
        assert_eq!(payload["block"]["height"], json!("1"));
        assert_eq!(payload["block"]["hash"], hash(1));
        // The payer: a native transfer's `from`, a token transfer's first indexed topic.
        let payer = if payload["asset"] == NATIVE {
            PAYER
        } else {
            ZERO_ADDRESS
        };
        assert_eq!(payload["from"], payer);
    }
    let listed: Vec<String> = sqlx::query_scalar("SELECT sender FROM transfers ORDER BY asset")
        .fetch_all(&app.db)
        .await
        .unwrap();
    assert_eq!(
        listed,
        [ZERO_ADDRESS, PAYER],
        "token, then native, by asset id"
    );
}

#[tokio::test]
async fn unconfigured_tokens_removed_logs_and_failed_receipts_do_not_match() {
    let rpc = FakeRpc::start().await;
    {
        let mut data = rpc.data.lock().unwrap();
        data.receipts.get_mut(&hash(100)).unwrap()["status"] = json!("0x0");
        data.logs = vec![
            log(201, 1, OTHER_TOKEN),
            log(202, 1, TOKEN),
            log(203, 99, TOKEN),
        ];
        data.logs[1]["removed"] = json!(true);
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    step(&app).await.unwrap();
    assert_eq!(count(&app, "transfers").await, 0);
    assert_eq!(count(&app, "transfer_events").await, 0);
    assert_eq!(count(&app, "webhook_deliveries").await, 0);
    let calls = rpc.data.lock().unwrap().calls.clone();
    let filter = &calls.iter().find(|c| c["method"] == "eth_getLogs").unwrap()["params"][0];
    assert_eq!(filter["address"], TOKEN);
    assert_eq!(filter["topics"][0], TOPIC);
    assert_eq!(filter["blockHash"], hash(1));
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 2;
        data.blocks.insert(2, block(2, 2, 1, vec![native(101)]));
        data.receipts
            .insert(hash(101), json!({"status":"0x1","blockHash":hash(2)}));
        data.logs = vec![log(204, 2, TOKEN)];
    }
    step(&app).await.unwrap();
    assert_eq!(count(&app, "transfers").await, 2);
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 3;
        data.blocks.insert(3, block(3, 3, 2, vec![native(102)]));
        data.receipts
            .insert(hash(102), json!({"status":"0x1","blockHash":hash(3)}));
        data.logs = vec![log(205, 3, TOKEN)];
    }
    step(&app).await.unwrap();
    assert_eq!(count(&app, "transfers").await, 4);
}

#[tokio::test]
async fn scanner_enforces_contract_and_topic_even_when_rpc_ignores_filters() {
    let rpc = FakeRpc::start().await;
    {
        let mut data = rpc.data.lock().unwrap();
        data.ignore_log_filters = true;
        data.receipts.get_mut(&hash(100)).unwrap()["status"] = json!("0x0");
        let mut wrong_topic = log(202, 1, TOKEN);
        wrong_topic["topics"][0] = json!(hash(999));
        data.logs = vec![log(201, 1, OTHER_TOKEN), wrong_topic];
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    step(&app).await.unwrap();
    assert_eq!(count(&app, "transfers").await, 0);
    assert_eq!(count(&app, "transfer_events").await, 0);
}

#[tokio::test]
async fn chain_id_mismatch_leaves_checkpoint_untouched_and_worker_unready() {
    let rpc = FakeRpc::start().await;
    rpc.data.lock().unwrap().chain_id = 1;
    let app = app(&rpc, None).await;
    seed(&app).await;
    assert!(
        step(&app)
            .await
            .unwrap_err()
            .to_string()
            .contains("RPC chain mismatch")
    );
    assert_eq!(next(&app).await, 1);
    assert_eq!(count(&app, "chain_blocks").await, 0);
    assert_eq!(count(&app, "transfers").await, 0);
    assert!(
        rpc.data
            .lock()
            .unwrap()
            .calls
            .iter()
            .all(|c| c["method"] == "eth_chainId")
    );
    assert_worker_unready(&app).await;
}

#[tokio::test]
async fn unconfirmed_reorg_retracts_every_delivered_or_pending_seen_then_rescans() {
    let rpc = FakeRpc::start().await;
    let app = app(&rpc, None).await;
    seed(&app).await;
    step(&app).await.unwrap();
    // One `seen` was delivered, the other is still pending: both receivers-to-be are retracted.
    sqlx::query("UPDATE webhook_deliveries SET sent_at=1 WHERE event_id=(SELECT id FROM transfer_events ORDER BY id LIMIT 1)").execute(&app.db).await.unwrap();
    {
        let mut data = rpc.data.lock().unwrap();
        data.blocks.insert(1, block(1, 11, 0, vec![]));
        data.logs.clear();
    }
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["orphaned", "orphaned"]);
    assert_eq!(next(&app).await, 1);
    assert_eq!(count(&app, "chain_blocks").await, 0);
    // Each of the two transfers gained an `orphaned` event and an `orphaned` delivery: after the
    // pending `seen`, which the receiver still gets first, then its retraction, in that order.
    assert_eq!(count(&app, "transfer_events").await, 4);
    assert_eq!(count(&app, "webhook_deliveries").await, 4);
    assert_eq!(sequence(&app).await, None);
    step(&app).await.unwrap();
    assert_eq!(next(&app).await, 2);
    assert_eq!(states(&app).await, vec!["orphaned", "orphaned"]);
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 2;
        data.blocks.insert(2, block(2, 12, 11, vec![native(101)]));
        data.receipts
            .insert(hash(101), json!({"status":"0x1","blockHash":hash(12)}));
        data.logs = vec![log(201, 12, TOKEN)];
    }
    step(&app).await.unwrap();
    assert_eq!(count(&app, "transfers").await, 4);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM transfers WHERE state='seen'")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        2
    );
    assert_eq!(sequence(&app).await, None);
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 3;
        data.blocks.insert(3, block(3, 13, 12, vec![]));
    }
    step(&app).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM transfers WHERE state='orphaned'")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM transfers WHERE state='confirmed'")
            .fetch_one(&app.db)
            .await
            .unwrap(),
        2
    );
    assert_eq!(sequence(&app).await, Some(1));
}

#[tokio::test]
async fn a_transfer_seen_orphaned_seen_again_and_confirmed_emits_each_transition_once() {
    let rpc = FakeRpc::start().await;
    let app = app(&rpc, None).await;
    seed(&app).await;
    // A second receiver that never gets its `seen` delivered.
    sqlx::query("INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at) VALUES('wh_unsent',1,'http://127.0.0.1:1','[\"seen\"]','unused',0)").execute(&app.db).await.unwrap();
    rpc.data.lock().unwrap().logs.clear();
    step(&app).await.unwrap();
    sqlx::query("UPDATE webhook_deliveries SET sent_at=1 WHERE webhook_id='wh_test'")
        .execute(&app.db)
        .await
        .unwrap();
    // The block is replaced by one without the transaction.
    rpc.data
        .lock()
        .unwrap()
        .blocks
        .insert(1, block(1, 11, 0, vec![]));
    step(&app).await.unwrap();
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["orphaned"]);
    // The transaction is mined again, in a later block.
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 2;
        data.blocks.insert(2, block(2, 12, 11, vec![native(100)]));
        data.receipts
            .insert(hash(100), json!({"status":"0x1","blockHash":hash(12)}));
    }
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["seen"]);
    // Re-observing a live transfer emits nothing more.
    step(&app).await.unwrap();
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 3;
        data.blocks.insert(3, block(3, 13, 12, vec![]));
    }
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["confirmed"]);
    let events: Vec<String> =
        sqlx::query_scalar("SELECT event FROM transfer_events ORDER BY rowid")
            .fetch_all(&app.db)
            .await
            .unwrap();
    assert_eq!(events, ["seen", "orphaned", "seen", "confirmed"]);
    let deliveries: Vec<(String, String, bool)> = sqlx::query_as(
        "SELECT d.webhook_id,e.event,d.sent_at IS NOT NULL FROM webhook_deliveries d
         JOIN transfer_events e ON e.id=d.event_id ORDER BY e.rowid,d.webhook_id",
    )
    .fetch_all(&app.db)
    .await
    .unwrap();
    let row = |w: &str, e: &str, sent| (w.to_string(), e.to_string(), sent);
    assert_eq!(
        deliveries,
        vec![
            // wh_unsent's `seen` is still pending when the transfer is orphaned, so it is queued
            // to be told, in order after that `seen`, and again for the second `seen`.
            row("wh_test", "seen", true),
            row("wh_unsent", "seen", false),
            row("wh_test", "orphaned", false),
            row("wh_unsent", "orphaned", false),
            row("wh_test", "seen", false),
            row("wh_unsent", "seen", false),
            row("wh_test", "confirmed", false),
        ]
    );
}

#[tokio::test]
async fn confirmed_reorg_fails_closed_without_changing_events_or_checkpoint() {
    let rpc = FakeRpc::start().await;
    let mut app = app(&rpc, None).await;
    Arc::get_mut(&mut app).unwrap().config.chains[0].confirmations = 1;
    seed(&app).await;
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["confirmed", "confirmed"]);
    rpc.data
        .lock()
        .unwrap()
        .blocks
        .insert(1, block(1, 11, 0, vec![]));
    assert!(
        step(&app)
            .await
            .unwrap_err()
            .to_string()
            .contains("reorg crosses confirmed transfer")
    );
    assert_eq!(states(&app).await, vec!["confirmed", "confirmed"]);
    assert_eq!(next(&app).await, 2);
    assert_eq!(count(&app, "chain_blocks").await, 1);
    assert_eq!(count(&app, "transfer_events").await, 4);
    assert_eq!(count(&app, "webhook_deliveries").await, 4);
    assert_eq!(sequence(&app).await, Some(1));
    // Keep the delivery worker from attempting fixture-only encrypted secrets.
    sqlx::query("UPDATE webhooks SET next_attempt_at=?")
        .bind(payroof::time::now() + 3600)
        .execute(&app.db)
        .await
        .unwrap();
    assert_worker_unready(&app).await;
    assert_eq!(next(&app).await, 2);
    assert_eq!(states(&app).await, vec!["confirmed", "confirmed"]);
}

#[tokio::test]
async fn canonical_change_and_database_error_are_atomic() {
    let rpc = FakeRpc::start().await;
    let mut app = app(&rpc, None).await;
    Arc::get_mut(&mut app).unwrap().config.chains[0].confirmations = 1;
    seed(&app).await;
    rpc.data.lock().unwrap().canonical_override = Some(hash(99));
    assert!(
        step(&app)
            .await
            .unwrap_err()
            .to_string()
            .contains("block changed during scan")
    );
    assert_eq!(next(&app).await, 1);
    assert_eq!(count(&app, "transfers").await, 0);
    assert_eq!(count(&app, "chain_blocks").await, 0);
    rpc.data.lock().unwrap().canonical_override = None;
    // Failure late in the transaction must roll back transfers, events and deliveries.
    sqlx::query("CREATE TRIGGER reject_checkpoint BEFORE UPDATE OF next_height ON chain_state BEGIN SELECT RAISE(ABORT,'test checkpoint failure'); END").execute(&app.db).await.unwrap();
    assert!(step(&app).await.is_err());
    assert_eq!(next(&app).await, 1);
    for table in [
        "transfers",
        "transfer_events",
        "webhook_deliveries",
        "chain_blocks",
    ] {
        assert_eq!(count(&app, table).await, 0, "{table} must roll back");
    }
    assert_eq!(sequence(&app).await, None);
    sqlx::query("DROP TRIGGER reject_checkpoint")
        .execute(&app.db)
        .await
        .unwrap();
    step(&app).await.unwrap();
    assert_eq!(count(&app, "transfers").await, 2);
}

#[tokio::test]
async fn healthy_scanner_and_delivery_workers_make_readiness_available() {
    let rpc = FakeRpc::start().await;
    let app = app(&rpc, None).await;
    seed(&app).await;
    // No external webhook I/O: readiness still exercises both real worker loops.
    sqlx::query("DELETE FROM webhooks")
        .execute(&app.db)
        .await
        .unwrap();
    assert_eq!(
        ready(&app).await,
        axum::http::StatusCode::SERVICE_UNAVAILABLE
    );
    let _workers = Workers(payroof::workers::start(app.clone()));
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if ready(&app).await == axum::http::StatusCode::OK {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("healthy workers must become ready promptly");
    assert_eq!(next(&app).await, 2);
    assert_eq!(states(&app).await, vec!["seen", "seen"]);
}

struct DatabaseFile(std::path::PathBuf);
impl Drop for DatabaseFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
#[tokio::test]
async fn restart_reopens_durable_checkpoint_without_duplicate_events() {
    let rpc = FakeRpc::start().await;
    let file = DatabaseFile(std::env::temp_dir().join(format!(
        "payroof-scanner-{}.sqlite",
        payroof::security::secret::id("test_").unwrap()
    )));
    let first = app(&rpc, Some(&file.0)).await;
    seed(&first).await;
    step(&first).await.unwrap();
    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM transfers ORDER BY id")
        .fetch_all(&first.db)
        .await
        .unwrap();
    first.db.close().await;
    drop(first);
    let restarted = app(&rpc, Some(&file.0)).await;
    assert_eq!(next(&restarted).await, 2);
    assert_eq!(states(&restarted).await, vec!["seen", "seen"]);
    step(&restarted).await.unwrap(); // Already caught up: no replay.
    assert_eq!(count(&restarted, "transfer_events").await, 2);
    rpc.data.lock().unwrap().head = 2;
    step(&restarted).await.unwrap();
    step(&restarted).await.unwrap();
    assert_eq!(states(&restarted).await, vec!["confirmed", "confirmed"]);
    assert_eq!(count(&restarted, "transfer_events").await, 4);
    assert_eq!(count(&restarted, "webhook_deliveries").await, 4);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT id FROM transfers ORDER BY id")
            .fetch_all(&restarted.db)
            .await
            .unwrap(),
        ids
    );
    assert_eq!(sequence(&restarted).await, Some(1));
    restarted.db.close().await;
}

#[tokio::test]
async fn unconfigured_tokens_are_never_recorded() {
    let rpc = FakeRpc::start().await;
    {
        // The node returns every log, including a token nobody configured.
        let mut data = rpc.data.lock().unwrap();
        data.ignore_log_filters = true;
        data.logs.push(log(200, 1, TOKEN));
        data.logs.push(log(201, 1, OTHER_TOKEN));
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    step(&app).await.unwrap();
    let assets: Vec<String> = sqlx::query_scalar("SELECT asset FROM transfers ORDER BY asset")
        .fetch_all(&app.db)
        .await
        .unwrap();
    assert_eq!(assets, vec![token_asset(), NATIVE.to_string()]);
}

#[tokio::test]
async fn a_chain_without_a_start_height_begins_at_its_head_once() {
    let rpc = FakeRpc::start().await;
    rpc.data.lock().unwrap().head = 42;
    let first = app(&rpc, None).await;
    let mut chain = first.config.chains[0].clone();
    chain.start_height = None;
    let http = scanner::rpc::Rpc::new(&chain).unwrap();
    scanner::init(&first, &chain, &http).await.unwrap();
    assert_eq!(next(&first).await, 42);
    // Later starts keep the recorded position.
    rpc.data.lock().unwrap().head = 50;
    scanner::init(&first, &chain, &http).await.unwrap();
    assert_eq!(next(&first).await, 42);
    // A configured height is used as given.
    let other = app(&rpc, None).await;
    scanner::init(&other, &other.config.chains[0], &http)
        .await
        .unwrap();
    assert_eq!(next(&other).await, 1);
}

fn methods(rpc: &FakeRpc) -> Vec<String> {
    let mut data = rpc.data.lock().unwrap();
    data.calls
        .drain(..)
        .map(|c| c["method"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn unchanged_head_costs_one_request_and_a_batch_catches_up_in_one_step() {
    let rpc = FakeRpc::start().await;
    rpc.data.lock().unwrap().head = 2;
    let app = app(&rpc, None).await;
    seed(&app).await;
    let chain = &app.config.chains[0];
    let client = scanner::rpc::Rpc::new(chain).unwrap();
    let mut state = scanner::ScanState::default();
    // Both blocks in one step; the second is chained by parentHash, not re-fetched.
    let outcome = scanner::scan(&app, chain, &client, &mut state, 20)
        .await
        .unwrap();
    assert!(!outcome.behind);
    assert_eq!(next(&app).await, 3);
    // Idle: the first idle step re-verifies the tip, later ones only ask for the head.
    scanner::scan(&app, chain, &client, &mut state, 20)
        .await
        .unwrap();
    methods(&rpc);
    for _ in 0..3 {
        scanner::scan(&app, chain, &client, &mut state, 20)
            .await
            .unwrap();
    }
    assert_eq!(methods(&rpc), vec!["eth_blockNumber"; 3]);
    // A new block resumes full work.
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 3;
        data.blocks.insert(3, block(3, 3, 2, vec![]));
    }
    scanner::scan(&app, chain, &client, &mut state, 20)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 4);
}

#[tokio::test]
async fn full_transactions_are_requested_only_when_a_native_asset_is_watched() {
    let rpc = FakeRpc::start().await;
    let app = app(&rpc, None).await;
    seed(&app).await;
    let mut chain = app.config.chains[0].clone();
    chain.assets.retain(|a| a.kind != "native");
    let client = scanner::rpc::Rpc::new(&chain).unwrap();
    scanner::scan(&app, &chain, &client, &mut Default::default(), 1)
        .await
        .unwrap();
    let flags: Vec<Value> = rpc
        .data
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c["method"] == "eth_getBlockByNumber")
        .map(|c| c["params"][1].clone())
        .collect();
    assert!(!flags.is_empty() && flags.iter().all(|f| f == false));
    assert_eq!(count(&app, "transfers").await, 1); // the token transfer only
}

#[tokio::test]
async fn a_lagging_node_is_ignored_and_a_dead_primary_fails_over() {
    let rpc = FakeRpc::start().await;
    let app = app(&rpc, None).await;
    seed(&app).await;
    let mut chain = app.config.chains[0].clone();
    chain.rpc = serde_json::from_value(json!(["http://127.0.0.1:1/KEY", rpc.url])).unwrap();
    let client = scanner::rpc::Rpc::new(&chain).unwrap();
    let mut state = scanner::ScanState::default();
    rpc.data.lock().unwrap().head = 500;
    scanner::scan(&app, &chain, &client, &mut state, 1)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 2); // served by the second endpoint
    // The only node now reports a head far below the one seen: treated as no new block.
    rpc.data.lock().unwrap().head = 3;
    methods(&rpc);
    let outcome = scanner::scan(&app, &chain, &client, &mut state, 20)
        .await
        .unwrap();
    assert!(!outcome.behind);
    assert_eq!(next(&app).await, 2);
    assert_eq!(methods(&rpc), vec!["eth_blockNumber"]);
}

#[tokio::test]
async fn idle_workers_poll_at_the_configured_interval_without_rewriting_heartbeats() {
    let rpc = FakeRpc::start().await;
    let mut app = app(&rpc, None).await;
    Arc::get_mut(&mut app).unwrap().config.chains[0].poll_interval_ms = Some(200);
    seed(&app).await;
    sqlx::query("DELETE FROM webhooks")
        .execute(&app.db)
        .await
        .unwrap();
    let _workers = Workers(payroof::workers::start(app.clone()));
    tokio::time::timeout(Duration::from_secs(3), async {
        while ready(&app).await != axum::http::StatusCode::OK {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("workers become ready");
    let beats = || async {
        sqlx::query_as::<_, (String, i64)>("SELECT name,heartbeat FROM worker_state ORDER BY name")
            .fetch_all(&app.db)
            .await
            .unwrap()
    };
    // Let the scanner reach the idle state (block 1 and 2 scanned, then head only).
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (before, calls_before) = (beats().await, rpc.data.lock().unwrap().calls.len());
    assert_eq!(before.len(), 2);
    tokio::time::sleep(Duration::from_millis(2100)).await;
    let polls = rpc.data.lock().unwrap().calls.len() - calls_before;
    // ~10 polls of eth_blockNumber at 200 ms, and no heartbeat write in between.
    assert!((5..=14).contains(&polls), "{polls} idle requests");
    assert_eq!(beats().await, before);
    assert_eq!(ready(&app).await, axum::http::StatusCode::OK);
}

#[tokio::test]
async fn a_block_missing_below_the_head_is_retried_not_an_error() {
    let rpc = FakeRpc::start().await;
    let app = app(&rpc, None).await;
    seed(&app).await;
    let chain = &app.config.chains[0];
    let client = scanner::rpc::Rpc::new(chain).unwrap();
    let mut state = scanner::ScanState::default();
    // The node reports head 3 before it can return block 3 (a lagging backend).
    rpc.data.lock().unwrap().head = 3;
    let outcome = scanner::scan(&app, chain, &client, &mut state, 20)
        .await
        .unwrap();
    assert!(!outcome.behind);
    assert_eq!(next(&app).await, 3);
    // Once the block is served, scanning resumes from the same height.
    rpc.data
        .lock()
        .unwrap()
        .blocks
        .insert(3, block(3, 3, 2, vec![]));
    scanner::scan(&app, chain, &client, &mut state, 20)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 4);
}

/// Replaces the node's chain with blocks `from..=to` (hash = `base + height`, each chained to
/// the previous one; `from` is chained to hash `base + from - 1`) and sets the head.
fn set_chain(data: &mut RpcData, base: u64, from: u64, to: u64) {
    for n in from..=to {
        data.blocks
            .insert(n, block(n, base + n, base + n - 1, vec![]));
    }
    data.head = to;
}
fn log_at(tx: u64, height: u64, block_id: u64) -> Value {
    let mut l = log(tx, block_id, TOKEN);
    l["blockNumber"] = json!(format!("0x{height:x}"));
    l
}
fn getlogs(rpc: &FakeRpc) -> (usize, usize) {
    let data = rpc.data.lock().unwrap();
    let calls = data.calls.iter().filter(|c| c["method"] == "eth_getLogs");
    let ranges = calls
        .clone()
        .filter(|c| c["params"][0].get("fromBlock").is_some())
        .count();
    (ranges, calls.count() - ranges)
}
async fn catch_up_app(rpc: &FakeRpc) -> App {
    {
        let mut data = rpc.data.lock().unwrap();
        data.blocks.clear();
        data.receipts.clear();
        data.logs.clear();
        set_chain(&mut data, 0, 1, 150);
    }
    let app = app(rpc, None).await;
    seed(&app).await;
    app
}

#[tokio::test]
async fn range_catch_up_observes_150_blocks_in_two_steps() {
    let rpc = FakeRpc::start().await;
    let app = catch_up_app(&rpc).await;
    {
        let mut data = rpc.data.lock().unwrap();
        data.blocks.insert(10, block(10, 10, 9, vec![native(100)]));
        data.receipts
            .insert(hash(100), json!({"status":"0x1","blockHash":hash(10)}));
        // Deep in the range, and inside the live margin next to the head.
        data.logs = vec![log_at(200, 20, 20), log_at(201, 149, 149)];
    }
    let chain = &app.config.chains[0];
    let client = scanner::rpc::Rpc::new(chain).unwrap();
    let mut state = scanner::ScanState::default();
    let first = scanner::scan(
        &app,
        chain,
        &client,
        &mut state,
        scanner::MAX_BLOCKS_PER_STEP,
    )
    .await
    .unwrap();
    assert!(first.behind);
    assert_eq!(next(&app).await, 101);
    let second = scanner::scan(
        &app,
        chain,
        &client,
        &mut state,
        scanner::MAX_BLOCKS_PER_STEP,
    )
    .await
    .unwrap();
    assert!(!second.behind);
    assert_eq!(next(&app).await, 151);
    assert_eq!(count(&app, "chain_blocks").await, 150);
    assert_eq!(count(&app, "transfers").await, 3);
    assert_eq!(states(&app).await, vec!["confirmed"; 3]);
    let heights: Vec<i64> =
        sqlx::query_scalar("SELECT block_height FROM transfers ORDER BY block_height")
            .fetch_all(&app.db)
            .await
            .unwrap();
    assert_eq!(heights, vec![10, 20, 149]);
    // Two range queries cover everything but the newest blocks, which are asked by hash.
    let (ranges, by_hash) = getlogs(&rpc);
    assert_eq!((ranges, by_hash), (2, 4));
    let block_requests = rpc
        .data
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c["method"] == "eth_getBlockByNumber")
        .count();
    // 150 blocks + one parent check and one tip check per window, not 3 per block.
    assert!(block_requests <= 150 + 4, "{block_requests}");
}

#[tokio::test]
async fn range_logs_with_a_foreign_block_hash_are_replaced_by_the_blocks_own_logs() {
    let rpc = FakeRpc::start().await;
    let app = catch_up_app(&rpc).await;
    {
        let mut data = rpc.data.lock().unwrap();
        // Block 20: a stale-fork log next to the real one; block 30: only a stale-fork log.
        data.logs = vec![
            log_at(300, 20, 9999),
            log_at(200, 20, 20),
            log_at(301, 30, 9998),
        ];
    }
    let chain = &app.config.chains[0];
    let client = scanner::rpc::Rpc::new(chain).unwrap();
    scanner::scan(&app, chain, &client, &mut Default::default(), 100)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 101);
    let txs: Vec<String> = sqlx::query_scalar("SELECT transaction_id FROM transfers")
        .fetch_all(&app.db)
        .await
        .unwrap();
    assert_eq!(txs, vec![hash(200)]);
    let calls = rpc.data.lock().unwrap().calls.clone();
    let asked: Vec<&Value> = calls
        .iter()
        .filter(|c| c["method"] == "eth_getLogs" && c["params"][0].get("blockHash").is_some())
        .map(|c| &c["params"][0]["blockHash"])
        .collect();
    assert!(asked.contains(&&json!(hash(20))) && asked.contains(&&json!(hash(30))));
}

#[tokio::test]
async fn a_log_range_the_node_refuses_is_split_without_cooling_the_endpoint() {
    let rpc = FakeRpc::start().await;
    let app = catch_up_app(&rpc).await;
    {
        let mut data = rpc.data.lock().unwrap();
        data.max_log_range = Some(10);
        data.logs = vec![log_at(200, 5, 5), log_at(201, 95, 95)];
    }
    let chain = &app.config.chains[0];
    let client = scanner::rpc::Rpc::new(chain).unwrap();
    let mut state = scanner::ScanState::default();
    scanner::scan(&app, chain, &client, &mut state, 100)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 101);
    assert_eq!(count(&app, "transfers").await, 2);
    assert!(client.retry_in().is_none());
    assert_eq!(client.pressure(), 0);
    let (ranges, _) = getlogs(&rpc);
    assert!(ranges > 10, "{ranges} range requests");
    // The scanner remembers the node's limit: the next window needs no failed attempts.
    methods(&rpc);
    scanner::scan(&app, chain, &client, &mut state, 100)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 151);
}

#[tokio::test]
async fn a_reorg_below_a_scanned_window_is_rewound_and_the_new_chain_rescanned() {
    let rpc = FakeRpc::start().await;
    let app = catch_up_app(&rpc).await;
    {
        let mut data = rpc.data.lock().unwrap();
        set_chain(&mut data, 0, 1, 59);
        data.logs = vec![log_at(200, 59, 59)];
    }
    let chain = &app.config.chains[0];
    let client = scanner::rpc::Rpc::new(chain).unwrap();
    let mut state = scanner::ScanState::default();
    scanner::scan(&app, chain, &client, &mut state, 100)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 60);
    assert_eq!(states(&app).await, vec!["seen"]);
    // The chain forks at 58 and grows to 140, with a transfer on the new branch.
    {
        let mut data = rpc.data.lock().unwrap();
        set_chain(&mut data, 1000, 58, 140);
        data.blocks.get_mut(&58).unwrap()["parentHash"] = json!(hash(57));
        data.logs = vec![log_at(201, 100, 1100)];
    }
    for _ in 0..20 {
        let outcome = scanner::scan(&app, chain, &client, &mut state, 100)
            .await
            .unwrap();
        if !outcome.behind {
            break;
        }
    }
    assert_eq!(next(&app).await, 141);
    assert_eq!(count(&app, "chain_blocks").await, 140);
    let tip: String = sqlx::query_scalar("SELECT hash FROM chain_blocks WHERE height=140")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(tip, hash(1140));
    let rows: Vec<(String, i64)> =
        sqlx::query_as("SELECT state,block_height FROM transfers ORDER BY block_height")
            .fetch_all(&app.db)
            .await
            .unwrap();
    assert_eq!(
        rows,
        vec![("orphaned".to_string(), 59), ("confirmed".to_string(), 100)]
    );
}

#[tokio::test]
async fn blocks_of_a_window_that_do_not_chain_are_cut_off_and_refetched() {
    let rpc = FakeRpc::start().await;
    let app = catch_up_app(&rpc).await;
    rpc.data.lock().unwrap().blocks.get_mut(&21).unwrap()["parentHash"] = json!(hash(9999));
    let chain = &app.config.chains[0];
    let client = scanner::rpc::Rpc::new(chain).unwrap();
    let mut state = scanner::ScanState::default();
    scanner::scan(&app, chain, &client, &mut state, 100)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 21); // blocks 1..=20 chain; the rest are not committed
    assert!(
        scanner::scan(&app, chain, &client, &mut state, 100)
            .await
            .err()
            .expect("must fail")
            .to_string()
            .contains("inconsistent parent")
    );
    assert_eq!(next(&app).await, 21);
    rpc.data.lock().unwrap().blocks.get_mut(&21).unwrap()["parentHash"] = json!(hash(20));
    scanner::scan(&app, chain, &client, &mut state, 100)
        .await
        .unwrap();
    assert_eq!(next(&app).await, 121);
}

#[tokio::test]
async fn old_block_hashes_are_pruned_in_batches_and_recent_ones_kept() {
    use payroof::scanner::{KEPT_BLOCKS, PRUNE_BATCH};
    let rpc = FakeRpc::start().await;
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 3;
        data.blocks.insert(3, block(3, 3, 2, vec![]));
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    // A backlog left by earlier releases, which kept every block: below anything the chain scans.
    let backlog = 2 * PRUNE_BATCH + KEPT_BLOCKS;
    sqlx::query(
        "WITH RECURSIVE h(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM h WHERE n<?)
         INSERT INTO chain_blocks(chain,height,hash,parent_hash) SELECT ?, -n, 'old', 'old' FROM h",
    )
    .bind(backlog)
    .bind(CHAIN)
    .execute(&app.db)
    .await
    .unwrap();
    step(&app).await.unwrap();
    // One commit deletes at most one batch.
    assert_eq!(count(&app, "chain_blocks").await, backlog + 1 - PRUNE_BATCH);
    step(&app).await.unwrap();
    step(&app).await.unwrap();
    assert_eq!(next(&app).await, 4);
    let below: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM chain_blocks WHERE height < 4 - ?")
        .bind(KEPT_BLOCKS)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(below, 0);
    // The window behind the checkpoint stays, so rewinds still work.
    assert_eq!(count(&app, "chain_blocks").await, KEPT_BLOCKS - 1);
    let tip: Option<String> = sqlx::query_scalar("SELECT hash FROM chain_blocks WHERE height=3")
        .fetch_optional(&app.db)
        .await
        .unwrap();
    assert_eq!(tip, Some(hash(3)));
}

/// What each receiver's queue looks like: (event, delivered, given up), in delivery order.
async fn queue_of(app: &App, webhook: &str) -> Vec<(String, bool, bool)> {
    sqlx::query_as(
        "SELECT event,sent_at IS NOT NULL,failed_at IS NOT NULL FROM webhook_deliveries
         WHERE webhook_id=? ORDER BY id",
    )
    .bind(webhook)
    .fetch_all(&app.db)
    .await
    .unwrap()
}
fn queued(events: &[(&str, bool, bool)]) -> Vec<(String, bool, bool)> {
    events
        .iter()
        .map(|(event, sent, failed)| (event.to_string(), *sent, *failed))
        .collect()
}

/// Regression: a retraction used to be queued only for receivers that were *sent* the latest
/// `seen`. A receiver that was sent the first `seen` but whose second one was still pending when
/// the transfer was orphaned again got no second retraction.
#[tokio::test]
async fn every_receiver_with_a_live_seen_is_retracted_even_when_the_latest_seen_is_pending() {
    let rpc = FakeRpc::start().await;
    let app = app(&rpc, None).await;
    seed(&app).await;
    for (id, events) in [
        // Wants no `seen`, so there is nothing to retract for it.
        ("wh_confirmed_only", "[\"confirmed\"]"),
        // Its first `seen` is given up: that one needs no retraction.
        ("wh_gave_up", "[\"seen\"]"),
    ] {
        sqlx::query("INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at) VALUES(?,1,'http://127.0.0.1:1',?,'unused',0)")
            .bind(id)
            .bind(events)
            .execute(&app.db)
            .await
            .unwrap();
    }
    rpc.data.lock().unwrap().logs.clear();
    step(&app).await.unwrap(); // seen #1
    sqlx::query("UPDATE webhook_deliveries SET sent_at=1 WHERE webhook_id='wh_test'")
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("UPDATE webhook_deliveries SET failed_at=1 WHERE webhook_id='wh_gave_up'")
        .execute(&app.db)
        .await
        .unwrap();
    // The block is replaced (orphaned #1), then the transaction is mined again (seen #2) ...
    rpc.data
        .lock()
        .unwrap()
        .blocks
        .insert(1, block(1, 11, 0, vec![]));
    step(&app).await.unwrap();
    step(&app).await.unwrap();
    {
        let mut data = rpc.data.lock().unwrap();
        data.head = 2;
        data.blocks.insert(2, block(2, 12, 11, vec![native(100)]));
        data.receipts
            .insert(hash(100), json!({"status":"0x1","blockHash":hash(12)}));
    }
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["seen"]);
    // ... and that block is replaced too, while `seen` #2 is still waiting in every queue.
    rpc.data
        .lock()
        .unwrap()
        .blocks
        .insert(2, block(2, 14, 11, vec![]));
    step(&app).await.unwrap();
    assert_eq!(states(&app).await, vec!["orphaned"]);

    // The receiver that got `seen` #1 is retracted twice, once per `seen`, in order.
    assert_eq!(
        queue_of(&app, "wh_test").await,
        queued(&[
            ("seen", true, false),
            ("orphaned", false, false),
            ("seen", false, false),
            ("orphaned", false, false),
        ])
    );
    // The first `seen` was given up, so only the second one is retracted.
    assert_eq!(
        queue_of(&app, "wh_gave_up").await,
        queued(&[
            ("seen", false, true),
            ("seen", false, false),
            ("orphaned", false, false)
        ])
    );
    // Never subscribed to `seen`: never retracted.
    assert_eq!(queue_of(&app, "wh_confirmed_only").await, queued(&[]));
    // Every orphaned transition is one event, however many receivers it reaches.
    let events: Vec<String> =
        sqlx::query_scalar("SELECT event FROM transfer_events ORDER BY rowid")
            .fetch_all(&app.db)
            .await
            .unwrap();
    assert_eq!(events, ["seen", "orphaned", "seen", "orphaned"]);
}

/// A transfer's deliveries to one receiver are queued in the order its events happened, and a
/// receiver that is backing off keeps its schedule when more deliveries arrive.
#[tokio::test]
async fn deliveries_are_queued_in_event_order_and_do_not_reset_a_backoff() {
    let rpc = FakeRpc::start().await;
    let app = app(&rpc, None).await;
    seed(&app).await;
    sqlx::query("UPDATE webhooks SET next_attempt_at=NULL")
        .execute(&app.db)
        .await
        .unwrap();
    rpc.data.lock().unwrap().logs.clear();
    step(&app).await.unwrap(); // seen: an idle receiver becomes due now
    let due: Option<i64> = sqlx::query_scalar("SELECT next_attempt_at FROM webhooks")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert!(due.is_some_and(|due| due <= payroof::time::now()));
    let later = payroof::time::now() + 3600;
    sqlx::query("UPDATE webhooks SET next_attempt_at=?")
        .bind(later)
        .execute(&app.db)
        .await
        .unwrap();
    rpc.data.lock().unwrap().head = 2;
    step(&app).await.unwrap(); // confirmed: queued behind the seen, schedule untouched
    assert_eq!(
        queue_of(&app, "wh_test").await,
        queued(&[("seen", false, false), ("confirmed", false, false)])
    );
    let kept: Option<i64> = sqlx::query_scalar("SELECT next_attempt_at FROM webhooks")
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(kept, Some(later));
    let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM webhook_deliveries ORDER BY id")
        .fetch_all(&app.db)
        .await
        .unwrap();
    assert!(ids.windows(2).all(|w| w[0] < w[1]));
}

// ---------------------------------------------------------------------------------------------
// Holdings: confirmed movements of the watched address, applied at the confirmation depth (2).
// ---------------------------------------------------------------------------------------------

fn pad(address: &str) -> String {
    format!("0x{}{}", "0".repeat(24), &address[2..])
}
/// A `Transfer` of `amount` (decimal) of `contract` in block `block_id`.
fn token_transfer(tx: u64, block_id: u64, from: &str, to: &str, amount: u64) -> Value {
    json!({"address":TOKEN,"blockHash":hash(block_id),"transactionHash":hash(tx),"logIndex":"0x0","removed":false,
           "topics":[TOPIC,pad(from),pad(to)],"data":format!("0x{amount:064x}")})
}
fn native_tx(tx: u64, from: &str, to: &str, value: u128) -> Value {
    json!({"hash":hash(tx),"from":from,"to":to,"value":format!("0x{value:x}"),"gasPrice":"0x1"})
}
fn receipt(block_id: u64, status: &str, extra: Value) -> Value {
    let mut r = json!({"status":status,"blockHash":hash(block_id)});
    r.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    r
}
/// Empty blocks 1..=n chained as `base + height` (so a second call with another base forks).
fn empty_chain(data: &mut RpcData, base: u64, n: u64) {
    data.blocks.clear();
    set_chain(data, base, 1, n);
    data.receipts.clear();
    data.logs.clear();
}
/// The one holdings row, as (balance, approximate, payers).
async fn held(app: &App, asset: &str) -> Option<(String, bool, Vec<String>)> {
    sqlx::query("SELECT balance,approximate,payers_json FROM holdings WHERE asset=?")
        .bind(asset)
        .fetch_optional(&app.db)
        .await
        .unwrap()
        .map(|r| {
            (
                num_bigint_decimal(r.get::<&[u8], _>("balance")),
                r.get::<bool, _>("approximate"),
                serde_json::from_str(r.get("payers_json")).unwrap(),
            )
        })
}
fn num_bigint_decimal(bytes: &[u8]) -> String {
    assert_eq!(bytes.len(), 32);
    bytes
        .iter()
        .fold(0u128, |acc, b| {
            acc.checked_mul(256).unwrap() + u128::from(*b)
        })
        .to_string()
}
async fn total(app: &App, asset: &str) -> Option<(String, i64)> {
    sqlx::query("SELECT total,addresses FROM holding_totals WHERE asset=?")
        .bind(asset)
        .fetch_optional(&app.db)
        .await
        .unwrap()
        .map(|r| (r.get("total"), r.get("addresses")))
}
async fn applied_height(app: &App) -> i64 {
    sqlx::query_scalar("SELECT holdings_height FROM chain_state")
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn token_movements_in_and_out_apply_only_at_the_confirmation_depth() {
    let rpc = FakeRpc::start().await;
    {
        let mut data = rpc.data.lock().unwrap();
        empty_chain(&mut data, 0, 5);
        data.blocks.insert(1, block(1, 1, 0, vec![]));
        data.logs = vec![
            token_transfer(200, 1, PAYER, ADDRESS, 1000),
            token_transfer(201, 2, ADDRESS, ZERO_ADDRESS, 400),
            // Neither side is watched: no effect, and no per-address work.
            token_transfer(202, 2, PAYER, ZERO_ADDRESS, 5),
        ];
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    let asset = token_asset();
    step(&app).await.unwrap(); // block 1 seen
    assert_eq!(held(&app, &asset).await, None, "seen is not held");
    step(&app).await.unwrap(); // block 2: block 1 is 2 deep
    assert_eq!(
        held(&app, &asset).await,
        Some(("1000".into(), false, vec![PAYER.into()]))
    );
    assert_eq!(total(&app, &asset).await, Some(("1000".into(), 1)));
    assert_eq!(applied_height(&app).await, 1);
    // The spending of block 2 is recorded now and applied when block 3 is scanned.
    let pending: Vec<(i64, String)> = sqlx::query_as("SELECT block_height,amount FROM movements")
        .fetch_all(&app.db)
        .await
        .unwrap();
    assert_eq!(pending, [(2, "400".to_string())]);
    step(&app).await.unwrap();
    assert_eq!(
        held(&app, &asset).await,
        Some(("600".into(), false, vec![PAYER.into()]))
    );
    assert_eq!(total(&app, &asset).await, Some(("600".into(), 1)));
    assert_eq!(applied_height(&app).await, 2);
    // Scanning on, or repeating a step at the tip, never applies anything twice.
    for _ in 0..4 {
        step(&app).await.unwrap();
    }
    assert_eq!(
        held(&app, &asset).await,
        Some(("600".into(), false, vec![PAYER.into()]))
    );
    assert_eq!(total(&app, &asset).await, Some(("600".into(), 1)));
    assert_eq!(applied_height(&app).await, 4);
    // Spending everything leaves the row, empty, and the aggregate without the address.
    {
        let mut data = rpc.data.lock().unwrap();
        data.logs.push(token_transfer(203, 6, ADDRESS, PAYER, 600));
        for n in 6..=8 {
            data.blocks.insert(n, block(n, n, n - 1, vec![]));
        }
        data.head = 8;
    }
    for _ in 0..3 {
        step(&app).await.unwrap();
    }
    assert_eq!(
        held(&app, &asset).await,
        Some(("0".into(), false, vec![PAYER.into()]))
    );
    assert_eq!(total(&app, &asset).await, Some(("0".into(), 0)));
}

#[tokio::test]
async fn native_spending_costs_value_plus_fee_including_l1_and_failed_transactions() {
    let rpc = FakeRpc::start().await;
    let funded: u128 = 10u128.pow(18);
    {
        let mut data = rpc.data.lock().unwrap();
        empty_chain(&mut data, 0, 6);
        data.blocks.insert(
            1,
            block(1, 1, 0, vec![native_tx(100, PAYER, ADDRESS, funded)]),
        );
        data.blocks.insert(
            2,
            block(
                2,
                2,
                1,
                vec![
                    // Pays 100 plus 21000 gas at 1 gwei plus an L1 fee of 1000.
                    native_tx(101, ADDRESS, PAYER, 100),
                    // Unrelated traffic must not cost a receipt.
                    native_tx(102, PAYER, ZERO_ADDRESS, 5),
                ],
            ),
        );
        data.blocks.insert(
            3,
            block(
                3,
                3,
                2,
                // Reverted: only the fee is lost; the receipt has no effectiveGasPrice, so the
                // transaction's own gasPrice (1) applies. A zero-value transaction costs its fee too.
                vec![
                    native_tx(103, ADDRESS, PAYER, 777),
                    native_tx(104, ADDRESS, PAYER, 0),
                ],
            ),
        );
        data.receipts.insert(
            hash(100),
            receipt(
                1,
                "0x1",
                json!({"gasUsed":"0x5208","effectiveGasPrice":"0x1"}),
            ),
        );
        data.receipts.insert(
            hash(101),
            receipt(
                2,
                "0x1",
                json!({"gasUsed":"0x5208","effectiveGasPrice":"0x3b9aca00","l1Fee":"0x3e8"}),
            ),
        );
        data.receipts
            .insert(hash(103), receipt(3, "0x0", json!({"gasUsed":"0x64"})));
        data.receipts.insert(
            hash(104),
            receipt(
                3,
                "0x1",
                json!({"gasUsed":"0x5208","effectiveGasPrice":"0x2"}),
            ),
        );
        data.logs.clear();
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    for _ in 0..5 {
        step(&app).await.unwrap();
    }
    let fee_101 = 21_000u128 * 1_000_000_000 + 1000;
    let expected = funded - (100 + fee_101) - 100 - 21_000 * 2;
    assert_eq!(
        held(&app, NATIVE).await,
        Some((expected.to_string(), false, vec![PAYER.into()]))
    );
    assert_eq!(total(&app, NATIVE).await, Some((expected.to_string(), 1)));
    let receipts: Vec<String> = rpc
        .data
        .lock()
        .unwrap()
        .calls
        .iter()
        .filter(|c| c["method"] == "eth_getTransactionReceipt")
        .map(|c| c["params"][0].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(
        receipts.len(),
        4,
        "receipts only for transactions to or from a watched address: {receipts:?}"
    );
    assert!(!receipts.contains(&hash(102)));
}

#[tokio::test]
async fn spending_beyond_what_was_seen_clamps_to_zero_and_is_approximate() {
    let rpc = FakeRpc::start().await;
    {
        let mut data = rpc.data.lock().unwrap();
        empty_chain(&mut data, 0, 8);
        // Funds that predate scanning leave first, then a payment arrives.
        data.logs = vec![
            token_transfer(300, 1, ADDRESS, PAYER, 50),
            token_transfer(301, 3, PAYER, ADDRESS, 30),
        ];
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    let asset = token_asset();
    for _ in 0..2 {
        step(&app).await.unwrap();
    }
    assert_eq!(held(&app, &asset).await, Some(("0".into(), true, vec![])));
    assert_eq!(total(&app, &asset).await, Some(("0".into(), 0)));
    for _ in 0..3 {
        step(&app).await.unwrap();
    }
    // The flag stays: the balance may be lower than the truth.
    assert_eq!(
        held(&app, &asset).await,
        Some(("30".into(), true, vec![PAYER.into()]))
    );
    assert_eq!(total(&app, &asset).await, Some(("30".into(), 1)));
}

#[tokio::test]
async fn payers_are_distinct_most_recent_first_and_at_most_eight() {
    let rpc = FakeRpc::start().await;
    let payers: Vec<String> = (1..=10u64).map(|n| format!("0x{n:040x}")).collect();
    {
        let mut data = rpc.data.lock().unwrap();
        empty_chain(&mut data, 0, 14);
        for (n, payer) in payers.iter().enumerate() {
            data.logs.push(token_transfer(
                400 + n as u64,
                n as u64 + 1,
                payer,
                ADDRESS,
                1,
            ));
        }
        // The first payer pays again last: it moves to the front instead of repeating.
        data.logs
            .push(token_transfer(450, 11, &payers[0], ADDRESS, 1));
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    for _ in 0..13 {
        step(&app).await.unwrap();
    }
    let (balance, _, listed) = held(&app, &token_asset()).await.unwrap();
    assert_eq!(balance, "11");
    let mut expected = vec![payers[0].clone()];
    expected.extend(payers.iter().skip(2).rev().take(7).cloned());
    assert_eq!(listed, expected);
    assert_eq!(listed.len(), 8);
}

#[tokio::test]
async fn a_reorg_before_confirmation_never_touches_holdings() {
    let rpc = FakeRpc::start().await;
    {
        let mut data = rpc.data.lock().unwrap();
        empty_chain(&mut data, 0, 3);
        data.logs = vec![
            token_transfer(500, 1, PAYER, ADDRESS, 1000),
            token_transfer(501, 2, ADDRESS, PAYER, 900),
        ];
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    let asset = token_asset();
    step(&app).await.unwrap();
    step(&app).await.unwrap(); // block 2 seen; block 1 applied
    let before = held(&app, &asset).await;
    assert_eq!(before.as_ref().unwrap().0, "1000");
    assert_eq!(count_rows(&app, "movements").await, 1);
    // Block 2 is replaced by a block without the spending.
    {
        let mut data = rpc.data.lock().unwrap();
        data.blocks.insert(2, block(2, 22, 1, vec![]));
        data.blocks.insert(3, block(3, 23, 22, vec![]));
        data.logs.retain(|l| l["transactionHash"] != hash(501));
    }
    step(&app).await.unwrap(); // rewinds block 2
    assert_eq!(
        count_rows(&app, "movements").await,
        0,
        "unapplied movements go"
    );
    assert_eq!(held(&app, &asset).await, before);
    assert_eq!(applied_height(&app).await, 1);
    for _ in 0..3 {
        step(&app).await.unwrap();
    }
    assert_eq!(
        held(&app, &asset).await,
        before,
        "the orphaned spending never counted"
    );
    assert_eq!(total(&app, &asset).await, Some(("1000".into(), 1)));
    assert_eq!(applied_height(&app).await, 2);
}

#[tokio::test]
async fn a_reorg_below_applied_movements_fails_closed() {
    let rpc = FakeRpc::start().await;
    {
        let mut data = rpc.data.lock().unwrap();
        empty_chain(&mut data, 0, 3);
        data.logs = vec![token_transfer(600, 1, ADDRESS, PAYER, 5)];
    }
    let app = app(&rpc, None).await;
    seed(&app).await;
    for _ in 0..3 {
        step(&app).await.unwrap();
    }
    assert_eq!(applied_height(&app).await, 2);
    let before = held(&app, &token_asset()).await;
    {
        let mut data = rpc.data.lock().unwrap();
        for n in 1..=3 {
            data.blocks.insert(n, block(n, 50 + n, 50 + n - 1, vec![]));
        }
        data.logs.clear();
    }
    // Block 3 is rewound (nothing applied there), then block 2, then the applied block 1 is reached.
    let error = loop {
        if let Err(e) = step(&app).await {
            break e;
        }
        assert!(
            next(&app).await > 1,
            "must not rewind past the applied movement"
        );
    };
    assert!(
        error
            .to_string()
            .contains("reorg crosses applied holdings movement"),
        "{error}"
    );
    assert_eq!(held(&app, &token_asset()).await, before);
    assert_eq!(count_rows(&app, "movements").await, 1);
}

async fn count_rows(app: &App, table: &str) -> i64 {
    let query = match table {
        "movements" => "SELECT COUNT(*) FROM movements",
        _ => panic!("unsupported test table"),
    };
    sqlx::query_scalar(query).fetch_one(&app.db).await.unwrap()
}

#[tokio::test]
async fn applying_holdings_and_advancing_the_checkpoint_are_one_transaction() {
    let rpc = FakeRpc::start().await;
    {
        let mut data = rpc.data.lock().unwrap();
        empty_chain(&mut data, 0, 2);
        data.logs = vec![token_transfer(700, 1, PAYER, ADDRESS, 9)];
    }
    let mut app = app(&rpc, None).await;
    Arc::get_mut(&mut app).unwrap().config.chains[0].confirmations = 1;
    seed(&app).await;
    // The checkpoint write is the last statement; its failure undoes the balance written before it.
    sqlx::query("CREATE TRIGGER reject_checkpoint BEFORE UPDATE OF next_height ON chain_state BEGIN SELECT RAISE(ABORT,'test checkpoint failure'); END").execute(&app.db).await.unwrap();
    assert!(step(&app).await.is_err());
    assert_eq!(held(&app, &token_asset()).await, None);
    assert_eq!(total(&app, &token_asset()).await, None);
    assert_eq!(
        applied_height(&app).await,
        -1,
        "the applied height rolls back too"
    );
    sqlx::query("DROP TRIGGER reject_checkpoint")
        .execute(&app.db)
        .await
        .unwrap();
    step(&app).await.unwrap();
    assert_eq!(held(&app, &token_asset()).await.unwrap().0, "9");
    assert_eq!(applied_height(&app).await, 1);
    // A repeated step re-reads the tip and applies nothing again.
    step(&app).await.unwrap();
    assert_eq!(held(&app, &token_asset()).await.unwrap().0, "9");
}
