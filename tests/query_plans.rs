//! Every query that runs per block, per request, per delivery tick or per cleanup must be served
//! by an index and do bounded work, however many rows the tables hold. The tables are filled with
//! tens of thousands of rows and analysed (as `PRAGMA optimize` does in production), then the
//! planner's choice is asserted twice: the important queries use the index named for them, and no
//! query in `src/`, found by reading the sources, scans a large table or sorts.
use payroof::{delivery, http, maintenance, scanner};
use sqlx::{AssertSqlSafe, Row, SqlitePool, sqlite::SqlitePoolOptions};
use std::path::Path;

const ROWS: i64 = 30_000;

async fn database() -> SqlitePool {
    let db = SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&db).await.unwrap();
    sqlx::query("PRAGMA foreign_keys=OFF")
        .execute(&db)
        .await
        .unwrap();
    for setup in [
        "INSERT INTO chain_state(id,chain,next_height) VALUES(1,'eip155:1',30000),(2,'eip155:10',1)",
        "INSERT INTO projects(id,public_id,project,recovery_public_key,mode,created_at)
         VALUES(1,'prj_a','a',randomblob(32),'bip32',0),(2,'prj_b','b',randomblob(32),'bip32',0),
               (3,'prj_c','c',randomblob(32),'create2',0)",
    ] {
        sqlx::query(setup).execute(&db).await.unwrap();
    }
    // Each statement generates ROWS rows: `n(i)` counts from 0 to ?1-1.
    for rows in [
        "INSERT INTO chain_blocks SELECT 1,i,'h'||i,'h'||(i-1),i FROM n",
        "INSERT INTO addresses(id,project_id,address_index,reference,state,watch_until,open_transfers)
         SELECT i+1,1+i%3,i,'ref'||i,i%3,CASE WHEN i%3<2 THEN i END,i%7=0 FROM n",
        "INSERT INTO watched SELECT randomblob(20),i+1 FROM n",
        "INSERT INTO paid_addresses SELECT 1+i%3,i,1,i FROM n",
        "INSERT INTO create2_terms SELECT 3,1,i,zeroblob(20),zeroblob(32),zeroblob(20),NULL,0 FROM n",
        "INSERT INTO access SELECT 'acc_'||i,1+i%3,randomblob(32),'n','[]',i,
                CASE WHEN i%5=0 THEN i END FROM n",
        "INSERT INTO used_invites SELECT randomblob(32),1,i FROM n",
        "INSERT INTO pairings(id_hash,poll_hash,name,permissions_json,status,expires_at)
         SELECT randomblob(32),randomblob(32),'n','[]','pending',i FROM n",
        "INSERT INTO recovery_challenges SELECT randomblob(32),1,'c',i,NULL FROM n",
        "INSERT INTO altcha_replay SELECT randomblob(32),'project',i FROM n",
        "INSERT INTO transfers
         SELECT 'tr_'||i,1+i%3,1+i,1,'a','0xa','0xf','0xt'||i,0,'1',
                CASE WHEN i%100=0 THEN 'seen' ELSE 'confirmed' END,i,'h',i,NULL FROM n",
        "INSERT INTO transfer_events SELECT 'evt_'||i,'tr_'||i,'seen','{}',i FROM n",
        "INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at,
                              next_attempt_at)
         SELECT 'wh_'||i,1+i%3,'https://x','[]','x',0,CASE WHEN i%10=0 THEN i END FROM n",
        "INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at,
                                        next_attempt_at,sent_at,unavailable)
         SELECT 'wh_'||(i%100),'evt_'||i,'tr_'||i,'seen',i,CASE WHEN i%2=0 THEN i END,
                CASE WHEN i%2=1 THEN i END,i%8=0 FROM n",
    ] {
        let sql = format!(
            "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1) {rows}"
        );
        sqlx::query(AssertSqlSafe(sql))
            .bind(ROWS)
            .execute(&db)
            .await
            .unwrap();
    }
    sqlx::query("ANALYZE").execute(&db).await.unwrap();
    db
}

/// The number of parameters of a statement: `?N` or plain `?`, not mixed.
fn parameters(sql: &str) -> usize {
    let numbered = sql
        .split('?')
        .skip(1)
        .filter_map(|rest| {
            let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
            digits.parse::<usize>().ok()
        })
        .max();
    numbered.unwrap_or_else(|| sql.matches('?').count())
}

async fn plan(db: &SqlitePool, sql: &str) -> Vec<String> {
    let explain = format!("EXPLAIN QUERY PLAN {sql}");
    let mut query = sqlx::query(AssertSqlSafe(explain));
    for _ in 0..parameters(sql) {
        query = query.bind(1_i64);
    }
    query
        .fetch_all(db)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .iter()
        .map(|r| r.get::<String, _>("detail"))
        .collect()
}

/// Asserts that `sql` uses each of `indexes`, scans no table and needs no temporary sort.
async fn uses(db: &SqlitePool, sql: &str, indexes: &[&str]) {
    let plan = plan(db, sql).await;
    for index in indexes {
        assert!(
            plan.iter().any(|line| line.contains(index)),
            "{index} unused: {plan:?}\n{sql}"
        );
    }
    for line in &plan {
        assert!(!line.contains("TEMP B-TREE"), "sorts: {plan:?}\n{sql}");
        assert!(
            !line.starts_with("SCAN") || line.contains("json_each") || line == "SCAN CONSTANT ROW",
            "scans: {plan:?}\n{sql}"
        );
    }
}

/// The automatic index of a table's primary key or unique constraint.
fn automatic(table: &str) -> String {
    format!("sqlite_autoindex_{table}")
}

#[tokio::test]
async fn hot_and_cleanup_queries_use_their_indexes() {
    let db = database().await;
    // The scanner's lookup of a block window, and its own block bookkeeping.
    uses(&db, scanner::WATCHED, &["SEARCH watched USING PRIMARY KEY"]).await;
    uses(&db, scanner::PRUNE_BLOCKS, &["USING PRIMARY KEY"]).await;
    // Expiry, deletion and the report.
    use maintenance::lifecycle::*;
    uses(&db, DUE_TO_EXPIRE, &["address_active"]).await;
    uses(&db, DUE_TO_DELETE, &["address_expired"]).await;
    uses(&db, DUE_TRANSFERS, &["transfer_scan"]).await;
    uses(&db, OWES_DELIVERY, &["delivery_transfer"]).await;
    uses(
        &db,
        maintenance::stats::OLDEST_EXPIRED,
        &["address_expired"],
    )
    .await;
    // Age-based retention.
    uses(&db, maintenance::EXPIRED_PAIRINGS, &["pairing_expiry"]).await;
    uses(
        &db,
        maintenance::EXPIRED_RECOVERY_CHALLENGES,
        &["recovery_expiry"],
    )
    .await;
    uses(&db, maintenance::EXPIRED_ALTCHA_REPLAY, &["altcha_expiry"]).await;
    uses(
        &db,
        maintenance::FINISHED_DELIVERIES,
        &["delivery_finished"],
    )
    .await;
    uses(
        &db,
        maintenance::OLD_EVENTS,
        &["transfer_event_age", "delivery_event"],
    )
    .await;
    uses(&db, maintenance::REVOKED_ACCESS, &["access_revoked"]).await;
    // Delivery.
    use delivery::{queue, worker};
    uses(&db, queue::EXPIRED_DELIVERIES, &["delivery_pending"]).await;
    uses(&db, queue::PROMOTE, &["delivery_transfer"]).await;
    uses(&db, queue::RESCHEDULE, &["delivery_due"]).await;
    uses(&db, worker::DUE_RECEIVERS, &["webhook_due"]).await;
    uses(&db, worker::DUE_DELIVERY, &["delivery_due"]).await;
    uses(&db, worker::RELEASE, &["delivery_due"]).await;
    // The address feed.
    uses(&db, http::addresses::FEED, &["USING PRIMARY KEY"]).await;
    // `PUT` and the lookups of the scanner's commit, which are written where they are used.
    for (sql, index) in [
        (
            "SELECT id,address_index,state,watch_until FROM addresses
             WHERE project_id=? AND reference=?",
            automatic("addresses"),
        ),
        (
            "SELECT id,state FROM transfers WHERE project_id=? AND chain_id=?
             AND transaction_id=? AND event_index=? AND asset=? AND address=?",
            automatic("transfers"),
        ),
        (
            "SELECT a.id FROM watched w JOIN addresses a ON a.id=w.record_id
             JOIN projects p ON p.id=a.project_id WHERE w.address=?",
            "SEARCH w USING PRIMARY KEY".to_owned(),
        ),
        (
            "SELECT project_id FROM access WHERE secret_hash=? AND revoked_at IS NULL",
            automatic("access"),
        ),
    ] {
        uses(&db, sql, &[&index]).await;
    }
}

/// The SQL string literals of a source file, with `\` line continuations resolved.
fn statements(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = source;
    while let Some(start) = rest.find('"') {
        rest = &rest[start + 1..];
        let verb = ["SELECT", "UPDATE", "DELETE", "INSERT", "WITH"]
            .iter()
            .any(|verb| {
                rest.strip_prefix(verb)
                    .is_some_and(|tail| tail.starts_with([' ', '\n', '\\']))
            });
        if !verb {
            continue;
        }
        let mut sql = String::new();
        let mut chars = rest.char_indices().peekable();
        while let Some((at, c)) = chars.next() {
            match c {
                '"' => {
                    rest = &rest[at + 1..];
                    break;
                }
                '\\' => match chars.next() {
                    Some((_, '\n')) => while chars.next_if(|(_, c)| c.is_whitespace()).is_some() {},
                    Some((_, escaped)) => sql.push(escaped),
                    None => {}
                },
                c => sql.push(c),
            }
        }
        found.push(sql);
    }
    found
}

fn sources(directory: &Path, found: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(directory).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, found);
        } else if path.extension().is_some_and(|e| e == "rs") {
            let name = path.display().to_string();
            for sql in statements(&std::fs::read_to_string(&path).unwrap()) {
                found.push((name.clone(), sql));
            }
        }
    }
}

/// Tables with one row per chain or worker: scanning them is the cheapest plan.
const SMALL: [&str; 3] = ["chain_state", "worker_state", "server_counters"];

/// What may do more than a lookup, and why it stays bounded.
const ALLOWED: [(&str, &str); 2] = [
    // Once at start-up, only for a chain whose factory left the configuration.
    ("FROM create2_terms WHERE chain_id=?", "SCAN create2_terms"),
    // The receivers of one transfer: a handful.
    ("SELECT DISTINCT s.webhook_id", "TEMP B-TREE FOR DISTINCT"),
];

#[tokio::test]
async fn no_query_of_the_sources_scans_a_large_table_or_sorts() {
    let db = database().await;
    let mut found = Vec::new();
    sources(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
        &mut found,
    );
    let mut checked = 0;
    for (file, sql) in &found {
        // The pieces of the `expired!` macro; its statements are checked above by name.
        if sql.trim() == "DELETE FROM" || (sql.starts_with("INSERT") && !sql.contains("SELECT")) {
            continue;
        }
        checked += 1;
        for line in plan(&db, sql).await {
            let allowed = ALLOWED
                .iter()
                .any(|(query, step)| sql.contains(query) && line.contains(step));
            let small = SMALL.iter().any(|t| line == format!("SCAN {t}"));
            let scans = line.starts_with("SCAN")
                && !line.contains(" INDEX ")
                && !line.contains("json_each")
                && line != "SCAN CONSTANT ROW";
            assert!(
                allowed || small || !(scans || line.contains("TEMP B-TREE")),
                "{file}: {line}\n{sql}"
            );
        }
    }
    assert!(checked > 100, "only {checked} statements found");
}
