//! Load test, for development only.
//!
//! ```text
//! cargo run --release --example loadtest -- seed <db> <unpaid> <permanent>
//! cargo run --release --example loadtest -- run <db>
//! ```
//!
//! `seed` builds a new database through the real schema: `create2` and `bip32` projects with their
//! real addresses, one project with a quota of its own, and a slice of expired records waiting for
//! deletion. `run` measures it and prints one JSON object. `run` changes the database (it adds and
//! deletes records), so compare runs on copies of one seeded file.
use axum::{body::Body, http::Request};
use payroof::{
    App, State,
    config::Config,
    crypto::{bip32::derive_evm_address, create2, hex},
    domain::{
        access::Permission,
        watch_root::{WatchKey, WatchRoot},
    },
    http, maintenance, scanner,
    time::now,
};
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use std::{path::Path, sync::Arc, time::Instant};
use tower::ServiceExt;
use zeroize::Zeroizing;

const USAGE: &str = "usage: loadtest seed <db> <unpaid> <permanent> | loadtest run <db>";
const CHAINS: [&str; 2] = ["eip155:31337", "eip155:31338"];
const FACTORY: &str = "0x8761e36e97d902edad5c0766558109b66aaa63e8";
const MERCHANT: &str = "0x4444444444444444444444444444444444444444";
/// Projects besides the one the measurements use.
const PROJECTS: u64 = 200;
/// The project with its own quota, used for `PUT`.
const BUSY: &str = "prj_load_0";
/// Every tenth project is `bip32`.
const BIP32_EVERY: u64 = 10;
/// Percent of the unpaid records that are expired and due for deletion.
const EXPIRED_PERCENT: u64 = 5;
/// Records of one seeding transaction.
const BATCH: u64 = 10_000;
/// `PUT` requests of each kind.
const PUTS: usize = 2_000;
/// Scanner windows looked up, and their size.
const WINDOWS: usize = 200;
const WINDOW: usize = 1_000;

fn config(database: &str, records: i64) -> anyhow::Result<Config> {
    let chains: Vec<Value> = CHAINS
        .iter()
        .map(|id| {
            json!({"id":id,"name":id,"rpc":"http://127.0.0.1:1","confirmations":2,
                   "create2_factory":FACTORY,
                   "assets":[{"id":format!("{id}/slip44:60"),"kind":"native","symbol":"ETH",
                              "decimals":18,"retain_minimum":"500000000000000"}]})
        })
        .collect();
    let config: Config = serde_json::from_value(json!({
        "bind":"127.0.0.1:8080","origin":"http://127.0.0.1:8080","database":database,
        "development":true,"chains":chains,
        "addresses":{"server_unpaid":(records * 2).saturating_add(1_000_000),"min_free_bytes":0},
        "projects":{(BUSY):{"trusted":true,"unpaid_quota":1_000_000_000}},
        "limits":{"reads_per_minute":1_000_000,"allocations_per_minute":1_000_000,
                  "server_allocations_per_minute":1_000_000}
    }))?;
    config.validate()?;
    Ok(config)
}

fn name(project: u64) -> String {
    format!("prj_load_{project}")
}

fn root(project: u64) -> anyhow::Result<WatchRoot> {
    use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
    let mut chain_code = [7_u8; 32];
    chain_code[..8].copy_from_slice(&project.to_be_bytes());
    Ok(WatchRoot {
        family: "eip155".into(),
        path: "m/44'/60'/0'/1".into(),
        key: WatchKey {
            algorithm: "bip32-secp256k1".into(),
            public_key: URL_SAFE_NO_PAD.encode(::hex::decode(
                "0279be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
            )?),
            chain_code: URL_SAFE_NO_PAD.encode(chain_code),
        },
    })
}

/// What the addresses of a seeded project follow from.
enum Keys {
    Bip32(WatchKey),
    Create2([u8; 32]),
}

async fn seed_project(db: &mut SqliteConnection, project: u64) -> anyhow::Result<Keys> {
    let id = i64::try_from(project)? + 1;
    let bip32 = project % BIP32_EVERY == 1;
    let mut recovery = [0_u8; 32];
    recovery[..8].copy_from_slice(&project.to_be_bytes());
    sqlx::query(
        "INSERT INTO projects(id,public_id,project,recovery_public_key,mode,created_at)
         VALUES(?,?,?,?,?,?)",
    )
    .bind(id)
    .bind(name(project))
    .bind("shop")
    .bind(&recovery[..])
    .bind(if bip32 { "bip32" } else { "create2" })
    .bind(now())
    .execute(&mut *db)
    .await?;
    if bip32 {
        let root = root(project)?;
        sqlx::query(
            "INSERT INTO watch_roots(project_id,root_json,fingerprint,root_identity)
             VALUES(?,?,?,?)",
        )
        .bind(id)
        .bind(serde_json::to_string(&root)?)
        .bind(root.fingerprint()?)
        .bind(root.identity()?)
        .execute(db)
        .await?;
        return Ok(Keys::Bip32(root.key));
    }
    let namespace = create2::keccak(&recovery);
    let merchant = hex::address(MERCHANT).expect("a valid address");
    sqlx::query("INSERT INTO create2_projects(project_id,namespace,merchant) VALUES(?,?,?)")
        .bind(id)
        .bind(&namespace[..])
        .bind(&merchant[..])
        .execute(&mut *db)
        .await?;
    let factory = hex::address(FACTORY).expect("a valid address");
    let init = create2::init_code_hash(&merchant, None, 0);
    sqlx::query(
        "INSERT INTO create2_terms
         SELECT ?,id,0,?,?,?,NULL,0 FROM chain_state",
    )
    .bind(id)
    .bind(&factory[..])
    .bind(&init[..])
    .bind(&merchant[..])
    .execute(db)
    .await?;
    Ok(Keys::Create2(namespace))
}

/// The state and watch time of record `n`: the first `permanent` of every mix are paid, and some
/// unpaid ones have expired.
fn state(n: u64, unpaid: u64, permanent: u64, time: i64) -> (i64, Option<i64>) {
    let total = unpaid + permanent;
    // Permanent records are spread evenly over the indexes.
    let paid = (n + 1) * permanent / total > n * permanent / total;
    let spread = i64::try_from(n % 600_000).unwrap_or_default();
    if paid {
        (2, None)
    } else if n % 100 < EXPIRED_PERCENT {
        (1, Some(time - 3_600 - spread))
    } else {
        (0, Some(time + 3_600 + spread))
    }
}

async fn seed(path: &str, unpaid: u64, permanent: u64) -> anyhow::Result<()> {
    anyhow::ensure!(!Path::new(path).exists(), "{path} exists already");
    anyhow::ensure!(unpaid + permanent > 0, "nothing to seed");
    let started = Instant::now();
    let url = format!("sqlite://{path}");
    let config = config(&url, i64::try_from(unpaid + permanent)?)?;
    let pool = payroof::db::connect(&url).await?;
    // The projects the configuration names do not exist yet.
    let mut empty = config.clone();
    empty.projects.clear();
    payroof::startup::prepare(&pool, &empty).await?;
    let mut db = pool.acquire().await?;
    sqlx::query("PRAGMA synchronous=OFF")
        .execute(&mut *db)
        .await?;
    let factory = hex::address(FACTORY).expect("a valid address");
    let time = now();
    sqlx::query(
        "UPDATE chain_state SET start_height=1,next_height=1,final_height=1,final_time=?,
                backfilled=1,create2_factory=?",
    )
    .bind(time)
    .bind(&factory[..])
    .execute(&mut *db)
    .await?;
    let mut projects = Vec::new();
    for project in 0..=PROJECTS {
        projects.push(seed_project(&mut db, project).await?);
    }
    let init = create2::init_code_hash(&hex::address(MERCHANT).expect("valid"), None, 0);
    let total = unpaid + permanent;
    let mut first = 0;
    while first < total {
        let end = total.min(first + BATCH);
        let mut records = Vec::new();
        let mut watched = Vec::new();
        for n in first..end {
            let project = n % (PROJECTS + 1);
            let index = u32::try_from(n / (PROJECTS + 1))?;
            let address = match &projects[usize::try_from(project)?] {
                Keys::Bip32(key) => derive_evm_address(key, index)?,
                Keys::Create2(namespace) => create2::address(&factory, &init, namespace, index),
            };
            let (state, until) = state(n, unpaid, permanent, time);
            records.push(json!([
                n + 1,
                project + 1,
                index,
                format!("order-2026-{n:09}"),
                state,
                until
            ]));
            watched.push(json!([hex::encode(&address)[2..], n + 1]));
        }
        sqlx::query("BEGIN").execute(&mut *db).await?;
        sqlx::query(
            "INSERT INTO addresses(id,project_id,address_index,reference,state,watch_until)
             SELECT value->>0,value->>1,value->>2,value->>3,value->>4,value->>5 FROM json_each(?)",
        )
        .bind(serde_json::to_string(&records)?)
        .execute(&mut *db)
        .await?;
        sqlx::query(
            "INSERT INTO watched(address,record_id)
             SELECT unhex(value->>0),value->>1 FROM json_each(?)",
        )
        .bind(serde_json::to_string(&watched)?)
        .execute(&mut *db)
        .await?;
        sqlx::query("COMMIT").execute(&mut *db).await?;
        first = end;
        eprintln!("seeded {first}/{total}");
    }
    for sql in [
        "BEGIN",
        "INSERT INTO paid_addresses(project_id,seq,chain_id,address_index)
         SELECT project_id,ROW_NUMBER() OVER (PARTITION BY project_id ORDER BY id),
                (SELECT MIN(id) FROM chain_state),address_index
         FROM addresses WHERE state=2",
        "UPDATE projects SET
           next_address_index=COALESCE(c.next,0),unpaid=COALESCE(c.unpaid,0),
           permanent=COALESCE(c.permanent,0),next_paid_sequence=COALESCE(c.permanent,0)+1
         FROM (SELECT project_id,MAX(address_index)+1 AS next,SUM(state=0) AS unpaid,
                      SUM(state=2) AS permanent FROM addresses GROUP BY project_id) AS c
         WHERE projects.id=c.project_id",
        "UPDATE server_counters SET
           unpaid=(SELECT COUNT(*) FROM addresses WHERE state<2),
           expired=(SELECT COUNT(*) FROM addresses WHERE state=1),
           permanent=(SELECT COUNT(*) FROM addresses WHERE state=2)",
        "COMMIT",
        "PRAGMA optimize=0x10002",
        "PRAGMA wal_checkpoint(TRUNCATE)",
    ] {
        sqlx::query(sql).execute(&mut *db).await?;
    }
    drop(db);
    pool.close().await;
    println!(
        "{}",
        json!({"unpaid":unpaid,"permanent":permanent,"db_bytes":size(path),
               "seconds":started.elapsed().as_secs_f64()})
    );
    Ok(())
}

fn size(path: &str) -> u64 {
    ["", "-wal"]
        .iter()
        .filter_map(|suffix| std::fs::metadata(format!("{path}{suffix}")).ok())
        .map(|m| m.len())
        .sum()
}

fn percentiles(mut milliseconds: Vec<f64>) -> Value {
    milliseconds.sort_by(f64::total_cmp);
    let at = |p: usize| milliseconds[(milliseconds.len() - 1) * p / 100];
    json!({"p50":at(50),"p95":at(95),"p99":at(99)})
}

fn milliseconds(since: Instant) -> f64 {
    since.elapsed().as_secs_f64() * 1_000.0
}

/// One `PUT` through the router; its latency.
async fn put(app: &App, token: &str, reference: &str, expected: u16) -> anyhow::Result<f64> {
    let request = Request::builder()
        .method("PUT")
        .uri(format!("/v1/projects/shop/references/{reference}"))
        .header("authorization", format!("Bearer {token}"))
        .body(Body::empty())?;
    let started = Instant::now();
    let response = http::router(app.clone()).oneshot(request).await?;
    let latency = milliseconds(started);
    anyhow::ensure!(
        response.status() == expected,
        "PUT answered {}",
        response.status()
    );
    Ok(latency)
}

async fn measure(path: &str) -> anyhow::Result<()> {
    anyhow::ensure!(Path::new(path).exists(), "{path} does not exist");
    let url = format!("sqlite://{path}");
    let pool = payroof::db::connect(&url).await?;
    let records: i64 = sqlx::query_scalar("SELECT unpaid+permanent FROM server_counters")
        .fetch_one(&pool)
        .await?;
    let config = config(&url, records)?;
    payroof::startup::prepare(&pool, &config).await?;
    let db_bytes = size(path);
    let app: App = Arc::new(State::new(
        pool,
        config,
        Zeroizing::new([1; 32]),
        Zeroizing::new([2; 32]),
        Zeroizing::new("3".repeat(64)),
    ));
    for chain in &app.config.chains {
        app.factories.confirm(
            chain,
            chain.factory().expect("seeded"),
            create2::factory_runtime(),
        )?;
    }

    let mut tx = payroof::db::write(&app.db).await?;
    let project: i64 = sqlx::query_scalar("SELECT id FROM projects WHERE public_id=?")
        .bind(BUSY)
        .fetch_one(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM access WHERE project_id=?")
        .bind(project)
        .execute(&mut *tx)
        .await?;
    let (_, token) = http::auth::issue(&mut tx, project, "loadtest", &[Permission::References])
        .await
        .map_err(|_| anyhow::anyhow!("no credential issued"))?;
    tx.commit().await?;
    let run = now();
    let references: Vec<String> = (0..PUTS).map(|n| format!("load-{run}-{n:06}")).collect();
    let mut new = Vec::with_capacity(PUTS);
    for reference in &references {
        new.push(put(&app, &token, reference, 201).await?);
    }
    let mut repeat = Vec::with_capacity(PUTS);
    for reference in &references {
        repeat.push(put(&app, &token, reference, 200).await?);
    }

    // Windows of recipients, half of them watched.
    let mut windows = Vec::with_capacity(WINDOWS);
    for _ in 0..WINDOWS {
        let hits: Vec<Option<Vec<u8>>> = sqlx::query_scalar(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?)
             SELECT (SELECT address FROM watched WHERE address>=randomblob(20+0*i) LIMIT 1) FROM n",
        )
        .bind(i64::try_from(WINDOW / 2)?)
        .fetch_all(&app.db)
        .await?;
        let mut window: Vec<String> = hits
            .iter()
            .flatten()
            .filter_map(|a| <[u8; 20]>::try_from(a.as_slice()).ok())
            .map(|a| hex::encode(&a))
            .collect();
        while window.len() < WINDOW {
            let mut random = [0_u8; 20];
            getrandom::fill(&mut random).map_err(|e| anyhow::anyhow!("{e}"))?;
            window.push(hex::encode(&random));
        }
        windows.push(window);
    }
    let mut found = 0;
    let started = Instant::now();
    for window in &windows {
        let addresses: Vec<&str> = window.iter().map(String::as_str).collect();
        found += scanner::watched(&app.db, &addresses).await?.len();
    }
    let lookup_seconds = started.elapsed().as_secs_f64();

    let started = Instant::now();
    let stats = maintenance::stats::gather(&app).await?;
    let stats_ms = milliseconds(started);

    let started = Instant::now();
    let expired = maintenance::lifecycle::expire(&app).await?;
    let expire_ms = milliseconds(started);
    let started = Instant::now();
    let deleted = maintenance::lifecycle::delete_expired(&app).await?;
    let delete_ms = milliseconds(started);
    let per_thousand = |ms: f64, rows: u64| (rows > 0).then(|| ms * 1_000.0 / rows as f64);

    println!(
        "{}",
        json!({
            "records":records,"permanent":stats.permanent,"db_bytes":db_bytes,
            "put_new_ms":percentiles(new),"put_repeat_ms":percentiles(repeat),
            "lookup":{"window":WINDOW,"windows":WINDOWS,"hits":found,
                      "addresses_per_second":(WINDOW * WINDOWS) as f64 / lookup_seconds},
            "expire":{"rows":expired,"ms":expire_ms},
            "delete":{"rows":deleted,"ms":delete_ms,
                      "ms_per_batch":per_thousand(delete_ms, deleted)},
            "stats_ms":stats_ms
        })
    );
    app.db.close().await;
    Ok(())
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    match arguments
        .iter()
        .map(String::as_str)
        .collect::<Vec<_>>()
        .as_slice()
    {
        ["seed", path, unpaid, permanent] => seed(path, unpaid.parse()?, permanent.parse()?).await,
        ["run", path] => measure(path).await,
        _ => anyhow::bail!(USAGE),
    }
}
