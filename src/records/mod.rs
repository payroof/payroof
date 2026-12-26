//! Address records: one per project and reference, with the addresses it is watched at. Shared by
//! `PUT`, the scanner, the chain backfill and the cleanup.
mod project;
mod terms;

pub use project::{Keys, Project};
pub(crate) use terms::stored_factory;
pub use terms::{Offered, Term, current_term, offered};

use sqlx::{Row, SqliteConnection};
use std::collections::hash_map::Entry;

/// Watched until `watch_until`, then deleted.
pub const UNPAID: i64 = 0;
/// Unpaid and past `watch_until`: still watched until every chain has moved past it.
pub const EXPIRED: i64 = 1;
/// Paid: watched for good.
pub const PERMANENT: i64 = 2;

/// Records of one backfill transaction.
pub const BACKFILL_BATCH: i64 = 1_000;

/// Watches `address` for a record. Two records can never share an address.
pub async fn watch(
    db: &mut SqliteConnection,
    address: &[u8; 20],
    record: i64,
) -> anyhow::Result<()> {
    let inserted = sqlx::query(
        "INSERT INTO watched(address,record_id) VALUES(?,?) ON CONFLICT(address) DO NOTHING",
    )
    .bind(&address[..])
    .bind(record)
    .execute(&mut *db)
    .await?
    .rows_affected();
    if inserted == 0 {
        let owner: i64 = sqlx::query_scalar("SELECT record_id FROM watched WHERE address=?")
            .bind(&address[..])
            .fetch_one(db)
            .await?;
        anyhow::ensure!(owner == record, "address already belongs to another record");
    }
    Ok(())
}

/// A transfer of at least `retain_minimum` was confirmed: the record becomes permanent, and the
/// project's address feed gets its (chain, index) once.
pub async fn keep(db: &mut SqliteConnection, record: i64, chain: i64) -> anyhow::Result<()> {
    let row = sqlx::query("SELECT project_id,address_index,state FROM addresses WHERE id=?")
        .bind(record)
        .fetch_one(&mut *db)
        .await?;
    let (project, index, state): (i64, i64, i64) = (
        row.get("project_id"),
        row.get("address_index"),
        row.get("state"),
    );
    if state != PERMANENT {
        sqlx::query("UPDATE addresses SET state=?,watch_until=NULL WHERE id=?")
            .bind(PERMANENT)
            .bind(record)
            .execute(&mut *db)
            .await?;
        sqlx::query("UPDATE projects SET unpaid=unpaid-?,permanent=permanent+1 WHERE id=?")
            .bind(i64::from(state == UNPAID))
            .bind(project)
            .execute(&mut *db)
            .await?;
        sqlx::query(
            "UPDATE server_counters SET unpaid=unpaid-1,expired=expired-?,permanent=permanent+1",
        )
        .bind(i64::from(state == EXPIRED))
        .execute(&mut *db)
        .await?;
    }
    let added = sqlx::query(
        "INSERT INTO paid_addresses(project_id,seq,chain_id,address_index)
         SELECT id,next_paid_sequence,?,? FROM projects WHERE id=?
         ON CONFLICT(project_id,address_index,chain_id) DO NOTHING",
    )
    .bind(chain)
    .bind(index)
    .bind(project)
    .execute(&mut *db)
    .await?
    .rows_affected();
    if added > 0 {
        sqlx::query("UPDATE projects SET next_paid_sequence=next_paid_sequence+1 WHERE id=?")
            .bind(project)
            .execute(db)
            .await?;
    }
    Ok(())
}

/// Watches the next batch of records on a chain that just got a factory or returned to the
/// configuration. The transaction that finds no more records marks the chain done; returns
/// whether it did. Resumes where it stopped after a restart.
pub async fn backfill(app: &crate::App, chain: &crate::config::Chain) -> anyhow::Result<bool> {
    // Checked before every scan step: only a chain that is not done takes the write lock.
    let done: bool = sqlx::query_scalar("SELECT backfilled FROM chain_state WHERE chain=?")
        .bind(&chain.id)
        .fetch_one(&app.db)
        .await?;
    if done {
        return Ok(true);
    }
    let mut tx = crate::db::write(&app.db).await?;
    let row = sqlx::query("SELECT id,create2_factory,backfill_next FROM chain_state WHERE chain=?")
        .bind(&chain.id)
        .fetch_one(&mut *tx)
        .await?;
    let chain_id: i64 = row.get("id");
    let factory = terms::stored_factory(&row)?;
    if let Some(address) = factory {
        anyhow::ensure!(
            app.factories.verified(&chain.id, address),
            "waiting for factory verification before resuming backfill"
        );
    }
    // Without a factory no record has an address of its own on this chain.
    let rows = match factory {
        Some(_) => {
            sqlx::query(
                "SELECT a.id,a.project_id,a.address_index,p.address_source FROM addresses a
                 CROSS JOIN projects p ON p.id=a.project_id
                 WHERE a.id>? ORDER BY a.id LIMIT ?",
            )
            .bind(row.get::<i64, _>("backfill_next"))
            .bind(BACKFILL_BATCH)
            .fetch_all(&mut *tx)
            .await?
        }
        None => Vec::new(),
    };
    let Some(last) = rows.last().map(|r| r.get::<i64, _>("id")) else {
        sqlx::query("UPDATE chain_state SET backfilled=1 WHERE id=?")
            .bind(chain_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Ok(true);
    };
    let mut projects = std::collections::HashMap::new();
    for record in &rows {
        // A bip32 record has one address on every chain: it is watched already.
        if record.get::<&str, _>("address_source") != "create2" {
            continue;
        }
        let project_id: i64 = record.get("project_id");
        if let Entry::Vacant(entry) = projects.entry(project_id) {
            entry.insert(Project::load(&mut tx, project_id).await?);
        }
        let project = projects.get_mut(&project_id).expect("just inserted");
        let index = u32::try_from(record.get::<i64, _>("address_index"))?;
        if let Some(term) = current_term(&app.config, project, chain_id, factory) {
            project.ensure_term(&mut tx, term, None).await?;
        }
        if let Some(address) = project.address(chain_id, index)? {
            watch(&mut tx, &address, record.get("id")).await?;
        }
    }
    sqlx::query("UPDATE chain_state SET backfill_next=? WHERE id=?")
        .bind(last)
        .bind(chain_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(false)
}
