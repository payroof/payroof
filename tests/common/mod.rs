//! Shared test harness: an app on a fresh database, projects, requests, and a scriptable node.
#![allow(dead_code)]
use axum::{
    Json, Router,
    body::{Body, to_bytes},
    extract::{ConnectInfo, State as Extract},
    http::{Request, StatusCode},
    routing::post,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use payroof::{
    App, State,
    config::Config,
    domain::{
        access::ALL,
        watch_root::{WatchKey, WatchRoot},
    },
    http, scanner,
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tower::ServiceExt;
use zeroize::Zeroizing;

pub const CHAIN: &str = "eip155:31337";
pub const OTHER_CHAIN: &str = "eip155:31338";
pub const TOKEN: &str = "0x1111111111111111111111111111111111111111";
pub const PAYER: &str = "0x00000000000000000000000000000000000000aa";
pub const FACTORY: &str = "0x8761e36e97d902edad5c0766558109b66aaa63e8";
pub const FACTORY_2: &str = "0x2222222222222222222222222222222222222222";
pub const RECIPIENT: &str = "0x3333333333333333333333333333333333333333";
pub const MERCHANT: &str = "0x4444444444444444444444444444444444444444";
/// The `retain_minimum` of every test asset.
pub const MINIMUM: u64 = 1000;
pub const TRANSFER: &str = "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

pub fn native_asset(chain: &str) -> String {
    format!("{chain}/slip44:60")
}

pub fn chain(id: &str, rpc: &str) -> Value {
    json!({"id":id,"name":"Test chain","rpc":rpc,"confirmations":2,"start_height":1,"assets":[
        {"id":native_asset(id),"kind":"native","symbol":"ETH","decimals":18,"retain_minimum":"1000"},
        {"id":format!("{id}/erc20:{TOKEN}"),"kind":"erc20","symbol":"TEST","decimals":18,"retain_minimum":MINIMUM}
    ]})
}

/// A configuration as JSON, so tests can change any key before it is parsed.
pub fn settings() -> Value {
    json!({"bind":"127.0.0.1:8080","origin":"http://127.0.0.1:8080","database":"sqlite::memory:",
           "development":true,"chains":[chain(CHAIN, "http://127.0.0.1:1")],
           "limits":{"reads_per_minute":1000000,"mutations_per_minute":1000000,
                     "allocations_per_minute":1000000}})
}

pub fn parse(settings: Value) -> Config {
    let config: Config = serde_json::from_value(settings).unwrap();
    config.validate().unwrap();
    config
}

pub fn temporary() -> PathBuf {
    std::env::temp_dir().join(format!(
        "payroof-{}.sqlite",
        payroof::security::secret::id("test_").unwrap()
    ))
}

/// A database file, removed with its journals when dropped.
pub struct Database(pub PathBuf);
impl Database {
    pub fn new() -> Self {
        Self(temporary())
    }
}
impl Drop for Database {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

pub async fn pool(path: Option<&Path>) -> sqlx::SqlitePool {
    let options = match path {
        Some(path) => sqlx::sqlite::SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .busy_timeout(std::time::Duration::from_secs(5)),
        None => "sqlite::memory:".parse().unwrap(),
    }
    .foreign_keys(true);
    let db = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(if path.is_some() { 4 } else { 1 })
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    db
}

pub fn state(db: sqlx::SqlitePool, config: Config) -> State {
    State::new(
        db,
        config,
        Zeroizing::new([1; 32]),
        Zeroizing::new([2; 32]),
        Zeroizing::new("3".repeat(64)),
    )
}

/// An app as after startup, on the database at `path` or in memory.
pub async fn open(settings: Value, path: Option<&Path>) -> anyhow::Result<App> {
    let config = parse(settings);
    let db = pool(path).await;
    payroof::startup::prepare(&db, &config).await?;
    Ok(Arc::new(state(db, config)))
}

pub async fn app(settings: Value) -> App {
    open(settings, None).await.unwrap()
}

/// As if every configured chain had completed its start-up at height 1.
pub async fn ready(app: &App) {
    for chain in &app.config.chains {
        if let Some(factory) = chain.factory() {
            app.factories
                .confirm(chain, factory, payroof::crypto::create2::factory_runtime())
                .unwrap();
        }
        sqlx::query(
            "UPDATE chain_state SET start_height=1,next_height=1,backfilled=1,create2_factory=?
             WHERE chain=?",
        )
        .bind(chain.factory().map(|f| f.to_vec()))
        .bind(&chain.id)
        .execute(&app.db)
        .await
        .unwrap();
    }
}

pub fn root(seed: u8) -> WatchRoot {
    WatchRoot {
        family: "eip155".into(),
        path: "m/44'/60'/0'/1".into(),
        key: WatchKey {
            algorithm: "bip32-secp256k1".into(),
            public_key: URL_SAFE_NO_PAD.encode(
                hex::decode("0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")
                    .unwrap(),
            ),
            chain_code: URL_SAFE_NO_PAD.encode([seed; 32]),
        },
    }
}

async fn insert_project(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    name: &str,
    seed: u8,
    mode: &str,
) -> i64 {
    sqlx::query(
        "INSERT INTO projects(public_id,project,recovery_public_key,mode,created_at) VALUES(?,?,?,?,0)",
    )
    .bind(format!("prj_{seed}"))
    .bind(name)
    .bind(vec![seed; 32])
    .bind(mode)
    .execute(&mut **tx)
    .await
    .unwrap()
    .last_insert_rowid()
}

/// A `bip32` project `prj_<seed>`; returns its token.
pub async fn bip32(app: &App, name: &str, seed: u8) -> String {
    let root = root(seed);
    let mut tx = payroof::db::write(&app.db).await.unwrap();
    let id = insert_project(&mut tx, name, seed, "bip32").await;
    sqlx::query(
        "INSERT INTO watch_roots(project_id,root_json,fingerprint,root_identity) VALUES(?,?,?,?)",
    )
    .bind(id)
    .bind(serde_json::to_string(&root).unwrap())
    .bind(root.fingerprint().unwrap())
    .bind(root.identity().unwrap())
    .execute(&mut *tx)
    .await
    .unwrap();
    let (_, token) = http::auth::issue(&mut tx, id, "test", &ALL).await.unwrap();
    tx.commit().await.unwrap();
    token
}

/// A `create2` project `prj_<seed>` with namespace `[seed; 32]`; returns its token.
pub async fn create2(app: &App, name: &str, seed: u8) -> String {
    let mut tx = payroof::db::write(&app.db).await.unwrap();
    let id = insert_project(&mut tx, name, seed, "create2").await;
    sqlx::query("INSERT INTO create2_projects(project_id,namespace,merchant) VALUES(?,?,?)")
        .bind(id)
        .bind(vec![seed; 32])
        .bind(payroof::crypto::hex::address(MERCHANT).unwrap().to_vec())
        .execute(&mut *tx)
        .await
        .unwrap();
    let (_, token) = http::auth::issue(&mut tx, id, "test", &ALL).await.unwrap();
    tx.commit().await.unwrap();
    token
}

/// One request through the whole router.
pub async fn send(
    app: &App,
    method: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
    client: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if !token.is_empty() {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let mut req = req
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    if let Some(client) = client {
        let ip: std::net::IpAddr = client.parse().unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 1)));
    }
    let r = http::router(app.clone()).oneshot(req).await.unwrap();
    let status = r.status();
    let bytes = to_bytes(r.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

pub async fn get(app: &App, path: &str, token: &str) -> (StatusCode, Value) {
    send(app, "GET", path, token, None, None).await
}

pub async fn put(app: &App, project: &str, token: &str, reference: &str) -> (StatusCode, Value) {
    let path = format!("/v1/projects/{project}/references/{reference}");
    send(app, "PUT", &path, token, None, None).await
}

/// The address a `PUT` response lists for a chain.
pub fn destination(response: &Value, chain: &str) -> String {
    response["destinations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["chain"] == chain)
        .unwrap_or_else(|| panic!("no destination for {chain}: {response}"))["address"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub async fn number(app: &App, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&app.db).await.unwrap()
}

pub async fn run(app: &App, sql: &'static str) {
    sqlx::query(sql).execute(&app.db).await.unwrap();
}

/// Checks the counters against the rows they count.
pub async fn counters_match(app: &App) {
    let wrong: i64 = number(
        app,
        "SELECT (SELECT COUNT(*) FROM projects p WHERE
                   unpaid<>(SELECT COUNT(*) FROM addresses WHERE project_id=p.id AND state=0) OR
                   permanent<>(SELECT COUNT(*) FROM addresses WHERE project_id=p.id AND state=2))
              + (SELECT COUNT(*) FROM server_counters WHERE
                   unpaid<>(SELECT COUNT(*) FROM addresses WHERE state<2) OR
                   expired<>(SELECT COUNT(*) FROM addresses WHERE state=1) OR
                   permanent<>(SELECT COUNT(*) FROM addresses WHERE state=2))
              + (SELECT COUNT(*) FROM addresses a WHERE
                   open_transfers<>(SELECT COUNT(*) FROM transfers WHERE record_id=a.id))",
    )
    .await;
    assert_eq!(wrong, 0, "counters disagree with rows");
}

/// A payment in a block of the scripted node.
#[derive(Clone)]
pub struct Payment {
    pub tx: u64,
    pub to: String,
    pub amount: u64,
    /// `Some` for a token transfer with this log index.
    pub log_index: Option<u64>,
}
pub fn native(tx: u64, to: &str, amount: u64) -> Payment {
    Payment {
        tx,
        to: to.to_owned(),
        amount,
        log_index: None,
    }
}
pub fn token(tx: u64, to: &str, amount: u64, log_index: u64) -> Payment {
    Payment {
        log_index: Some(log_index),
        ..native(tx, to, amount)
    }
}

#[derive(Clone)]
struct Block {
    hash: u64,
    time: i64,
    payments: Vec<Payment>,
}
#[derive(Default)]
pub struct Chain {
    pub id: u64,
    blocks: Vec<Block>,
    mined: u64,
    /// Factories that answer `DEPOSIT_CODE_HASH()` correctly.
    pub factories: BTreeSet<String>,
    /// Optional runtime override, independent of the answer to the hash getter.
    pub factory_code: Option<String>,
    pub calls: BTreeMap<String, u64>,
}

/// A scripted node serving one chain; block heights start at 1.
pub struct Node {
    pub chain: Arc<Mutex<Chain>>,
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Node {
    fn drop(&mut self) {
        self.task.abort();
    }
}
fn word(n: u64) -> String {
    format!("0x{n:064x}")
}
impl Node {
    pub async fn start(id: u64) -> Self {
        let chain = Arc::new(Mutex::new(Chain {
            id,
            factories: BTreeSet::from([FACTORY.into()]),
            ..Chain::default()
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let router = Router::new()
            .route("/", post(reply))
            .with_state(chain.clone());
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        Self { chain, url, task }
    }
    /// Appends a block with this timestamp.
    pub fn mine(&self, time: i64, payments: Vec<Payment>) {
        let mut chain = self.chain.lock().unwrap();
        chain.mined += 1;
        let hash = chain.id * 1_000_000 + chain.mined;
        chain.blocks.push(Block {
            hash,
            time,
            payments,
        });
    }
    /// Drops every block from `height` on.
    pub fn drop_from(&self, height: usize) {
        self.chain.lock().unwrap().blocks.truncate(height - 1);
    }
}

fn answer(chain: &Chain, method: &str, params: &Value) -> Value {
    let number =
        |v: &Value| u64::from_str_radix(v.as_str().unwrap().trim_start_matches("0x"), 16).unwrap();
    let log = |block: &Block, p: &Payment| {
        json!({"address":TOKEN,"blockHash":word(block.hash),"transactionHash":word(p.tx),
               "logIndex":format!("0x{:x}", p.log_index.unwrap()),"removed":false,
               "topics":[TRANSFER, format!("0x{:0>64}", &PAYER[2..]), format!("0x{:0>64}", &p.to[2..])],
               "data":word(p.amount)})
    };
    let logs = |height: u64, block: &Block| -> Vec<Value> {
        block
            .payments
            .iter()
            .filter(|p| p.log_index.is_some())
            .map(|p| {
                let mut log = log(block, p);
                log["blockNumber"] = json!(format!("0x{height:x}"));
                log
            })
            .collect()
    };
    let at = |height: u64| chain.blocks.get((height as usize).wrapping_sub(1));
    match method {
        "eth_chainId" => json!(format!("0x{:x}", chain.id)),
        "eth_blockNumber" => json!(format!("0x{:x}", chain.blocks.len())),
        "eth_getBlockByNumber" => {
            let height = number(&params[0]);
            let Some(block) = at(height) else {
                return Value::Null;
            };
            let parent = at(height - 1).map_or(0, |b| b.hash);
            let transactions: Vec<Value> = block
                .payments
                .iter()
                .filter(|p| p.log_index.is_none())
                .map(|p| json!({"hash":word(p.tx),"from":PAYER,"to":p.to,"value":format!("0x{:x}", p.amount)}))
                .collect();
            json!({"number":params[0],"hash":word(block.hash),"parentHash":word(parent),
                   "timestamp":format!("0x{:x}", block.time),"transactions":transactions})
        }
        "eth_getTransactionReceipt" => chain
            .blocks
            .iter()
            .find(|b| b.payments.iter().any(|p| json!(word(p.tx)) == params[0]))
            .map_or(
                Value::Null,
                |b| json!({"status":"0x1","blockHash":word(b.hash)}),
            ),
        "eth_getLogs" => {
            let filter = &params[0];
            let heights = 1..=chain.blocks.len() as u64;
            let found: Vec<Value> = heights
                .filter(|&h| {
                    if filter.get("blockHash").is_some() {
                        filter["blockHash"] == word(at(h).unwrap().hash).as_str()
                    } else {
                        (number(&filter["fromBlock"])..=number(&filter["toBlock"])).contains(&h)
                    }
                })
                .flat_map(|h| logs(h, at(h).unwrap()))
                .collect();
            json!(found)
        }
        "eth_getCode" => {
            assert_eq!(params[1], "latest");
            if chain.factories.contains(params[0].as_str().unwrap()) {
                json!(
                    chain
                        .factory_code
                        .as_deref()
                        .unwrap_or_else(|| payroof::crypto::create2::factory_runtime())
                )
            } else {
                json!("0x")
            }
        }
        "eth_call" => {
            assert_eq!(
                params[0]["data"],
                payroof::crypto::create2::deposit_code_hash_call()
            );
            if chain.factories.contains(params[0]["to"].as_str().unwrap()) {
                json!(payroof::crypto::hex::encode(
                    &payroof::crypto::create2::deposit_code_hash()
                ))
            } else {
                json!("0x")
            }
        }
        method => panic!("unexpected RPC method: {method}"),
    }
}

async fn reply(
    Extract(chain): Extract<Arc<Mutex<Chain>>>,
    Json(request): Json<Value>,
) -> Json<Value> {
    let mut chain = chain.lock().unwrap();
    let method = request["method"].as_str().unwrap();
    *chain.calls.entry(method.to_owned()).or_default() += 1;
    let result = answer(&chain, method, &request["params"]);
    Json(json!({"jsonrpc":"2.0","id":request["id"],"result":result}))
}

/// Runs the start-up and then scans the chain `id` up to its head.
pub async fn scan(app: &App, id: &str) {
    let chain = app.config.chains.iter().find(|c| c.id == id).unwrap();
    let rpc = scanner::rpc::Rpc::new(chain).unwrap();
    let mut state = scanner::ScanState::default();
    while !scanner::start(app, chain, &rpc, &mut state).await.unwrap() {}
    while scanner::scan(app, chain, &rpc, &mut state, 100)
        .await
        .unwrap()
        .behind
    {}
}
