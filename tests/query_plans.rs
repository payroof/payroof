//! Every query that runs per block, per request or per delivery tick must be served by an index
//! and do bounded work, however many rows the tables hold. The tables are filled with tens of
//! thousands of rows and analysed (as `PRAGMA optimize` does in production), then the planner's
//! choice is asserted: the named index is used, nothing scans a whole table and nothing sorts.
use payroof::maintenance;
use sqlx::{AssertSqlSafe, Row, SqlitePool, sqlite::SqlitePoolOptions};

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
    // Each statement generates ROWS rows: `n(i)` counts from 0 to ?1-1.
    let fill = |sql: &'static str| {
        let db = db.clone();
        async move {
            sqlx::query(sql).bind(ROWS).execute(&db).await.unwrap();
        }
    };
    // Three projects sharing the references.
    sqlx::query("INSERT INTO projects(id,project,recovery_public_key,created_at) VALUES(1,'a',randomblob(32),0),(2,'b',randomblob(32),0),(3,'c',randomblob(32),0)")
        .execute(&db)
        .await
        .unwrap();
    fill("WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO receive_mappings(project_id,reference,address_index,address,confirmed_sequence,created_at)
          SELECT 1+i%3,'ref'||i,i,'0x'||printf('%040x',i),CASE WHEN i%10=0 THEN i END,0 FROM n")
        .await;
    fill("WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO transfers(id,project_id,mapping_id,chain,asset,address,sender,transaction_id,event_index,amount,state,block_height,block_hash)
          SELECT 'tr_'||i,1+i%3,1+i,'eip155:1','a','0xa','0xb','0xt'||i,0,'1',
                 CASE WHEN i<?1-50 THEN 'confirmed' ELSE 'seen' END,i,'0xh' FROM n")
        .await;
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO transfer_events(id,transfer_id,event,payload_json,created_at)
          SELECT 'evt_'||i,'tr_'||i,'seen','{}',i FROM n",
    )
    .await;
    for id in 0..20 {
        sqlx::query("INSERT INTO webhooks(id,project_id,url,events_json,secret_ciphertext,created_at,next_attempt_at) VALUES(?,1+?%3,'https://x','[]','x',0,CASE WHEN ?%2=0 THEN ? END)")
            .bind(format!("wh_{id}"))
            .bind(id)
            .bind(id)
            .bind(id)
            .bind(1_000_000)
            .execute(&db)
            .await
            .unwrap();
    }
    // Most deliveries are finished, a tail is pending.
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO webhook_deliveries(webhook_id,event_id,transfer_id,event,created_at,sent_at)
          SELECT 'wh_'||(i%20),'evt_'||i,'tr_'||i,'seen',i,CASE WHEN i<?1-500 THEN i END FROM n",
    )
    .await;
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO pairings(id_hash,poll_hash,name,permissions_json,status,expires_at)
          SELECT randomblob(32),randomblob(32),'n','[]','pending',i FROM n",
    )
    .await;
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO recovery_challenges(id_hash,project_id,challenge,expires_at)
          SELECT randomblob(32),1,'c',i FROM n",
    )
    .await;
    fill("WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO altcha_replay(fingerprint,purpose,expires_at) SELECT randomblob(32),'project',i FROM n")
        .await;
    fill("WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO rate_limits(identity,bucket,window,count,expires_at) SELECT randomblob(32),'b',i,1,i FROM n")
        .await;
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO access(id,project_id,secret_hash,name,permissions_json,created_at,revoked_at)
          SELECT 'acc_'||i,1+i%3,randomblob(32),'n','[]',i,CASE WHEN i%2=0 THEN i END FROM n",
    )
    .await;
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO chain_state(chain,next_height) SELECT 'c',1 FROM n WHERE i=0",
    )
    .await;
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO chain_blocks(chain,height,hash,parent_hash) SELECT 'c',i,'h','p' FROM n",
    )
    .await;
    // Holdings: every address holds something, balances spread over a thousand values so
    // ties exist; movements of the newest blocks are unapplied.
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO holdings(mapping_id,asset,project_id,address_index,balance,payers_json)
          SELECT 1+i,'a',1+i%3,i,unhex(printf('%064x',1+i%1000)),'[]' FROM n",
    )
    .await;
    sqlx::query("INSERT INTO holding_totals(project_id,asset,chain,total,addresses) VALUES(1,'a','c','1',1),(2,'a','c','1',1),(3,'a','c','1',1),(1,'b','c','1',1)")
        .execute(&db)
        .await
        .unwrap();
    fill(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<?1-1)
          INSERT INTO movements(chain,block_height,mapping_id,asset,transaction_id,event_index,amount)
          SELECT 'c',i,1+i,'a','0xt'||i,-1,'1' FROM n",
    )
    .await;
    sqlx::query("ANALYZE").execute(&db).await.unwrap();
    db
}

async fn plan(db: &SqlitePool, sql: &str) -> Vec<String> {
    sqlx::query(AssertSqlSafe(format!("EXPLAIN QUERY PLAN {sql}")))
        .fetch_all(db)
        .await
        .unwrap_or_else(|e| panic!("{e}: {sql}"))
        .iter()
        .map(|row| row.get::<String, _>("detail"))
        .collect()
}

/// Asserts the plan uses `index` (or, for `""`, only primary-key/unique lookups), reads no whole
/// table and sorts nothing.
async fn assert_indexed(db: &SqlitePool, name: &str, sql: &str, index: &str) {
    let plan = plan(db, sql).await;
    let shown = plan.join("\n  ");
    assert!(
        plan.iter().any(|step| step.contains(index)),
        "{name} must use {index}:\n  {shown}"
    );
    for step in &plan {
        let whole_table = step.starts_with("SCAN ")
            && !step.contains("USING")
            && !step.contains("json_each")
            && !step.starts_with("SCAN CONSTANT ROW");
        assert!(!whole_table, "{name} scans a whole table:\n  {shown}");
        assert!(!step.contains("TEMP B-TREE"), "{name} sorts:\n  {shown}");
    }
}

#[tokio::test]
async fn scanner_queries_use_indexes() {
    let db = database().await;
    for (name, sql, index) in [
        (
            "owned addresses of a window",
            "SELECT DISTINCT address FROM receive_mappings WHERE address IN (SELECT value FROM json_each(?))",
            "mapping_address",
        ),
        (
            "owners of an address",
            "SELECT id,project_id FROM receive_mappings WHERE address=?",
            "mapping_address",
        ),
        (
            "confirm transfers deep enough",
            "UPDATE transfers SET state='confirmed' WHERE chain=? AND state='seen' AND block_height<=? RETURNING id,mapping_id,block_height",
            "transfer_scan",
        ),
        (
            "reorg crosses a confirmed transfer?",
            "SELECT EXISTS(SELECT 1 FROM transfers WHERE chain=? AND block_height>=? AND state='confirmed')",
            "transfer_scan",
        ),
        (
            "orphan unconfirmed transfers",
            "UPDATE transfers SET state='orphaned' WHERE chain=? AND block_height>=? AND state='seen' RETURNING id",
            "transfer_scan",
        ),
        (
            "next confirmation sequence",
            "UPDATE receive_mappings SET confirmed_sequence=(SELECT COALESCE(MAX(confirmed_sequence),0)+1 FROM receive_mappings WHERE project_id=(SELECT project_id FROM receive_mappings WHERE id=?1) AND confirmed_sequence IS NOT NULL) WHERE id=?1 AND confirmed_sequence IS NULL",
            "mapping_confirmed",
        ),
        (
            "block hash to rewind to",
            "SELECT hash FROM chain_blocks WHERE chain=? AND height=?",
            "sqlite_autoindex_chain_blocks",
        ),
        (
            "prune old block hashes",
            "DELETE FROM chain_blocks WHERE rowid IN (SELECT rowid FROM chain_blocks WHERE chain=? AND height<? ORDER BY height LIMIT ?)",
            "sqlite_autoindex_chain_blocks",
        ),
        (
            "movements to apply",
            "SELECT block_height,mapping_id,asset,amount FROM movements WHERE chain=? AND block_height>? AND block_height<=? ORDER BY block_height,id",
            "movement_height",
        ),
        (
            "reorg crosses an applied movement?",
            "SELECT EXISTS(SELECT 1 FROM movements m WHERE m.chain=?1 AND m.block_height>=?2 AND m.block_height<=(SELECT holdings_height FROM chain_state WHERE chain=?1))",
            "movement_height",
        ),
        (
            "drop unapplied movements of a reorg",
            "DELETE FROM movements WHERE chain=? AND block_height>=?",
            "movement_height",
        ),
        (
            "prune old movements",
            "DELETE FROM movements WHERE id IN (SELECT id FROM movements WHERE chain=? AND block_height<? ORDER BY block_height LIMIT ?)",
            "movement_height",
        ),
        (
            "applied height of a chain",
            "SELECT holdings_height FROM chain_state WHERE chain=?",
            "sqlite_autoindex_chain_state",
        ),
        (
            "balance of an address",
            "SELECT project_id,address_index,balance,approximate,payers_json FROM holdings WHERE mapping_id=? AND asset=?",
            "PRIMARY KEY",
        ),
        (
            "aggregate of an asset",
            "SELECT total,addresses FROM holding_totals WHERE project_id=? AND asset=?",
            "PRIMARY KEY",
        ),
        (
            "event payload of a transfer",
            "SELECT t.*,p.project,m.reference FROM transfers t JOIN projects p ON p.id=t.project_id JOIN receive_mappings m ON m.id=t.mapping_id WHERE t.id=?",
            "sqlite_autoindex_transfers",
        ),
    ] {
        assert_indexed(&db, name, sql, index).await;
    }
}

#[tokio::test]
async fn delivery_queries_use_indexes() {
    let db = database().await;
    for (name, sql, index) in [
        (
            "receivers that are due",
            "SELECT id,url,secret_ciphertext FROM webhooks WHERE next_attempt_at<=? ORDER BY next_attempt_at LIMIT ?",
            "webhook_due",
        ),
        (
            "head of a receiver's queue",
            "SELECT d.id,d.event_id,d.attempts,e.payload_json FROM webhook_deliveries d JOIN transfer_events e ON e.id=d.event_id WHERE d.webhook_id=? AND d.sent_at IS NULL AND d.failed_at IS NULL ORDER BY d.id LIMIT 1",
            "delivery_pending",
        ),
        (
            "receiver drained?",
            "UPDATE webhooks SET next_attempt_at=NULL WHERE id=? AND NOT EXISTS(SELECT 1 FROM webhook_deliveries WHERE webhook_id=webhooks.id AND sent_at IS NULL AND failed_at IS NULL)",
            "delivery_pending",
        ),
        (
            "receivers to retract from",
            "SELECT DISTINCT s.webhook_id FROM webhook_deliveries s WHERE s.transfer_id=? AND s.event='seen' AND s.failed_at IS NULL AND NOT EXISTS(SELECT 1 FROM webhook_deliveries o WHERE o.transfer_id=s.transfer_id AND o.webhook_id=s.webhook_id AND o.event='orphaned' AND o.id>s.id)",
            "delivery_transfer",
        ),
        (
            "receivers of a project",
            "SELECT id,events_json FROM webhooks WHERE project_id=?",
            "webhook_project",
        ),
    ] {
        assert_indexed(&db, name, sql, index).await;
    }
}

#[tokio::test]
async fn retention_statements_walk_an_index_in_age_order() {
    let db = database().await;
    for (name, sql, index) in [
        ("pairings", maintenance::EXPIRED_PAIRINGS, "pairing_expiry"),
        (
            "recovery",
            maintenance::EXPIRED_RECOVERY_CHALLENGES,
            "recovery_expiry",
        ),
        (
            "altcha",
            maintenance::EXPIRED_ALTCHA_REPLAY,
            "altcha_expiry",
        ),
        (
            "rate limits",
            maintenance::EXPIRED_RATE_LIMITS,
            "rate_limit_expiry",
        ),
        (
            "finished deliveries",
            maintenance::FINISHED_DELIVERIES,
            "delivery_age",
        ),
        (
            "abandoned deliveries",
            maintenance::ABANDONED_DELIVERIES,
            "delivery_age",
        ),
        ("old events", maintenance::OLD_EVENTS, "transfer_event_age"),
        (
            "revoked access",
            maintenance::REVOKED_ACCESS,
            "access_revoked",
        ),
    ] {
        assert_indexed(&db, name, sql, index).await;
    }
}

#[tokio::test]
async fn request_queries_use_indexes() {
    let db = database().await;
    for (name, sql, index) in [
        (
            "authenticate a token",
            "SELECT t.id,t.project_id,t.permissions_json,p.project FROM access t JOIN projects p ON p.id=t.project_id WHERE secret_hash=? AND revoked_at IS NULL",
            "sqlite_autoindex_access",
        ),
        (
            "list live credentials",
            "SELECT id,name,permissions_json,created_at FROM access WHERE project_id=? AND revoked_at IS NULL ORDER BY created_at,id",
            "access_live",
        ),
        (
            "count live credentials",
            "SELECT COUNT(*) FROM access WHERE project_id=? AND revoked_at IS NULL",
            "access_live",
        ),
        (
            "find a reference",
            "SELECT address FROM receive_mappings WHERE project_id=? AND reference=?",
            "sqlite_autoindex_receive_mappings",
        ),
        (
            "list a reference's transfers",
            "SELECT t.id,t.chain,t.asset,t.address,t.sender,t.transaction_id,t.amount,t.state,t.block_height,t.block_hash FROM transfers t JOIN receive_mappings m ON m.id=t.mapping_id AND m.project_id=t.project_id WHERE m.project_id=? AND m.reference=? ORDER BY t.block_height,t.id LIMIT ?",
            "transfer_mapping",
        ),
        (
            "paths, confirmed",
            "SELECT address_index,confirmed_sequence AS seq FROM receive_mappings WHERE project_id=? AND confirmed_sequence>? ORDER BY confirmed_sequence LIMIT ?",
            "mapping_confirmed",
        ),
        (
            "paths, all",
            "SELECT address_index,address_index+1 AS seq FROM receive_mappings WHERE project_id=? AND address_index>=? ORDER BY address_index LIMIT ?",
            "sqlite_autoindex_receive_mappings",
        ),
        (
            "holdings per asset",
            "SELECT t.chain,t.asset,t.total,t.addresses,(SELECT holdings_height FROM chain_state WHERE chain=t.chain) AS holdings_height FROM holding_totals t WHERE t.project_id=? AND t.addresses>0 ORDER BY t.asset",
            "PRIMARY KEY",
        ),
        (
            "addresses holding an asset, first page",
            "SELECT h.address_index,h.balance,h.approximate,h.payers_json,m.address,m.reference FROM holdings h JOIN receive_mappings m ON m.id=h.mapping_id WHERE h.project_id=? AND h.asset=? AND h.balance > zeroblob(32) ORDER BY h.balance DESC,h.address_index DESC LIMIT ?",
            "holding_rank",
        ),
        (
            "addresses holding an asset, next page",
            "SELECT h.address_index,h.balance,h.approximate,h.payers_json,m.address,m.reference FROM holdings h JOIN receive_mappings m ON m.id=h.mapping_id WHERE h.project_id=? AND h.asset=? AND h.balance > zeroblob(32) AND (h.balance,h.address_index) < (?,?) ORDER BY h.balance DESC,h.address_index DESC LIMIT ?",
            "holding_rank",
        ),
        (
            "live pairings",
            "SELECT COUNT(*) FROM pairings INDEXED BY pairing_expiry WHERE expires_at>? AND status IN ('pending','approved')",
            "pairing_expiry",
        ),
        (
            "a pairing",
            "SELECT name,permissions_json,status,expires_at FROM pairings WHERE id_hash=?",
            "sqlite_autoindex_pairings",
        ),
        (
            "rate limit counter",
            "INSERT INTO rate_limits(identity,bucket,window,count,expires_at) SELECT ?,?,?,1,? WHERE EXISTS(SELECT 1 FROM rate_limits WHERE identity=? AND bucket=? AND window=?) ON CONFLICT(identity,bucket,window) DO UPDATE SET count=count+1 RETURNING count",
            "sqlite_autoindex_rate_limits",
        ),
        (
            "key already used by a project",
            "SELECT EXISTS(SELECT 1 FROM projects WHERE recovery_public_key=?)",
            "sqlite_autoindex_projects",
        ),
    ] {
        assert_indexed(&db, name, sql, index).await;
    }
}
