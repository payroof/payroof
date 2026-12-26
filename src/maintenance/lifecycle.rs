//! The end of an unpaid address and of a transfer row.
//!
//! An address is watched until `watch_until`, then deleted once every configured chain has a
//! final block with a later timestamp and no transfer row of it is left. A transfer row goes
//! once no reorg can reach its block and no delivery of it is still owed.
use crate::{
    App,
    config::Config,
    records::{EXPIRED, Keys, Project, UNPAID},
    scanner,
    time::now,
};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Records changed by one transaction.
pub const BATCH: i64 = 1_000;
/// Transfer rows examined by one transaction.
const TRANSFER_BATCH: i64 = 500;
/// An orphaned transfer is kept at least this long, so that it is revived if mined again.
pub const ORPHAN_GRACE: i64 = 86_400;

pub const DUE_TO_EXPIRE: &str = "SELECT id,project_id FROM addresses
     WHERE state=0 AND watch_until<=? ORDER BY watch_until LIMIT ?";
/// Expired records without a transfer row that every chain has moved past, after a cursor.
pub const DUE_TO_DELETE: &str = "SELECT id,project_id,address_index,watch_until FROM addresses
     WHERE state=1 AND open_transfers=0 AND watch_until<?1 AND (watch_until,id)>(?2,?3)
     ORDER BY watch_until,id LIMIT ?4";
/// Confirmed or orphaned transfers below the oldest block a reorg can reach, after a cursor.
pub const DUE_TRANSFERS: &str = "SELECT rowid,id,record_id,block_height FROM transfers
     WHERE chain_id=?1 AND state=?2 AND block_height<?3 AND (block_height,rowid)>(?4,?5)
       AND COALESCE(orphaned_at,0)<=?6
     ORDER BY block_height,rowid LIMIT ?7";
/// Whether a transfer still owes a delivery of an event newer than `?2`.
pub const OWES_DELIVERY: &str = "SELECT EXISTS(SELECT 1 FROM webhook_deliveries
     WHERE transfer_id=?1 AND sent_at IS NULL AND failed_at IS NULL AND created_at>?2)";

/// Moves the records whose watch time passed to "expired", which frees their project's quota.
pub async fn expire(app: &App) -> anyhow::Result<u64> {
    let mut total = 0;
    loop {
        let mut tx = crate::db::write(&app.db).await?;
        let rows = sqlx::query(DUE_TO_EXPIRE)
            .bind(now())
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await?;
        let mut projects: BTreeMap<i64, i64> = BTreeMap::new();
        for row in &rows {
            sqlx::query("UPDATE addresses SET state=? WHERE id=?")
                .bind(EXPIRED)
                .bind(row.get::<i64, _>("id"))
                .execute(&mut *tx)
                .await?;
            *projects.entry(row.get("project_id")).or_default() += 1;
        }
        for (project, count) in projects {
            sqlx::query("UPDATE projects SET unpaid=unpaid-? WHERE id=?")
                .bind(count)
                .bind(project)
                .execute(&mut *tx)
                .await?;
        }
        sqlx::query("UPDATE server_counters SET expired=expired+?")
            .bind(rows.len() as i64)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        total += rows.len() as u64;
        if rows.len() < BATCH as usize {
            return Ok(total);
        }
    }
}

/// How far every configured chain has finally moved: expired records before `time` can go.
pub struct Horizon {
    /// `None` while some chain has no final block yet or is being backfilled.
    pub time: Option<i64>,
    /// The chain that is the furthest behind.
    pub chain: String,
}

pub async fn horizon(db: &mut SqliteConnection, config: &Config) -> anyhow::Result<Horizon> {
    let rows = sqlx::query("SELECT chain,final_time,backfilled FROM chain_state")
        .fetch_all(db)
        .await?;
    let mut horizon: Option<(Option<i64>, &str)> = None;
    for chain in &config.chains {
        let time = rows
            .iter()
            .find(|r| r.get::<&str, _>("chain") == chain.id)
            .filter(|r| r.get::<bool, _>("backfilled"))
            .and_then(|r| r.get::<Option<i64>, _>("final_time"));
        // `None` orders first: a chain without a final block holds everything back.
        if horizon.is_none_or(|(oldest, _)| time < oldest) {
            horizon = Some((time, &chain.id));
        }
    }
    let (time, chain) = horizon.ok_or_else(|| anyhow::anyhow!("no chain configured"))?;
    Ok(Horizon {
        time,
        chain: chain.to_owned(),
    })
}

/// Deletes the expired records that every chain has moved past. Returns how many.
pub async fn delete_expired(app: &App) -> anyhow::Result<u64> {
    let mut cursor = (i64::MIN, 0);
    let mut total = 0;
    loop {
        let mut connection = app.db.acquire().await?;
        let Some(time) = horizon(&mut connection, &app.config).await?.time else {
            return Ok(total);
        };
        let rows = sqlx::query(DUE_TO_DELETE)
            .bind(time)
            .bind(cursor.0)
            .bind(cursor.1)
            .bind(BATCH)
            .fetch_all(&mut *connection)
            .await?;
        let Some(last) = rows.last() else {
            return Ok(total);
        };
        cursor = (last.get("watch_until"), last.get("id"));
        // BIP-32 derivation is the slow part, and its result can never change: done before the
        // writer is taken.
        let mut derived = HashMap::new();
        let mut projects = HashMap::new();
        for row in &rows {
            let project: i64 = row.get("project_id");
            if let Entry::Vacant(entry) = projects.entry(project) {
                entry.insert(Project::load(&mut connection, project).await?);
            }
            let project = &projects[&project];
            if matches!(project.keys, Keys::Bip32(_)) {
                let index = u32::try_from(row.get::<i64, _>("address_index"))?;
                derived.insert(row.get::<i64, _>("id"), project.addresses(index)?);
            }
        }
        drop(connection);
        total += delete_batch(app, &rows, derived).await?;
        if rows.len() < BATCH as usize {
            return Ok(total);
        }
    }
}

async fn delete_batch(
    app: &App,
    rows: &[SqliteRow],
    mut derived: HashMap<i64, BTreeSet<[u8; 20]>>,
) -> anyhow::Result<u64> {
    let mut tx = crate::db::write(&app.db).await?;
    // Checked again: a chain may have started a backfill since the rows were read.
    let Some(time) = horizon(&mut tx, &app.config).await?.time else {
        return Ok(0);
    };
    let mut projects = HashMap::new();
    let mut deleted = 0;
    for row in rows {
        let record: i64 = row.get("id");
        let project: i64 = row.get("project_id");
        let index: i64 = row.get("address_index");
        // A `PUT` in between extended the record: it stays.
        let gone = sqlx::query(
            "DELETE FROM addresses WHERE id=? AND project_id=? AND address_index=?
             AND state=1 AND open_transfers=0 AND watch_until<?",
        )
        .bind(record)
        .bind(project)
        .bind(index)
        .bind(time)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        if gone == 0 {
            continue;
        }
        let addresses = match derived.remove(&record) {
            Some(addresses) => addresses,
            // Deposit addresses follow the terms as they are now, under the writer.
            None => {
                if let Entry::Vacant(entry) = projects.entry(project) {
                    entry.insert(Project::load(&mut tx, project).await?);
                }
                projects[&project].addresses(u32::try_from(index)?)?
            }
        };
        for address in addresses {
            sqlx::query("DELETE FROM watched WHERE address=? AND record_id=?")
                .bind(&address[..])
                .bind(record)
                .execute(&mut *tx)
                .await?;
        }
        deleted += 1;
    }
    sqlx::query("UPDATE server_counters SET unpaid=unpaid-?1,expired=expired-?1")
        .bind(deleted)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(u64::try_from(deleted)?)
}

/// Deletes the transfers, with their events and deliveries, that nothing can need again.
pub async fn delete_transfers(app: &App) -> anyhow::Result<u64> {
    let mut total = 0;
    for chain in &app.config.chains {
        let row = sqlx::query("SELECT id,next_height FROM chain_state WHERE chain=?")
            .bind(&chain.id)
            .fetch_one(&app.db)
            .await?;
        let Some(next) = row.get::<Option<i64>, _>("next_height") else {
            continue;
        };
        let below = next - scanner::kept_blocks(chain);
        for (state, orphaned_before) in
            [("confirmed", i64::MAX), ("orphaned", now() - ORPHAN_GRACE)]
        {
            let mut cursor = (i64::MIN, 0);
            loop {
                let rows = sqlx::query(DUE_TRANSFERS)
                    .bind(row.get::<i64, _>("id"))
                    .bind(state)
                    .bind(below)
                    .bind(cursor.0)
                    .bind(cursor.1)
                    .bind(orphaned_before)
                    .bind(TRANSFER_BATCH)
                    .fetch_all(&app.db)
                    .await?;
                let Some(last) = rows.last() else {
                    break;
                };
                cursor = (last.get("block_height"), last.get("rowid"));
                total += delete_transfer_batch(app, &rows, state).await?;
                if rows.len() < TRANSFER_BATCH as usize {
                    break;
                }
            }
        }
    }
    Ok(total)
}

async fn delete_transfer_batch(app: &App, rows: &[SqliteRow], state: &str) -> anyhow::Result<u64> {
    let mut tx = crate::db::write(&app.db).await?;
    let expired = now() - app.config.retention.delivery_seconds();
    let mut webhooks: BTreeSet<String> = BTreeSet::new();
    let mut deleted = 0;
    for row in rows {
        let transfer: &str = row.get("id");
        // Revived since it was read, or still owed to a receiver.
        let unchanged: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM transfers WHERE id=? AND state=?)")
                .bind(transfer)
                .bind(state)
                .fetch_one(&mut *tx)
                .await?;
        let owed: bool = sqlx::query_scalar(OWES_DELIVERY)
            .bind(transfer)
            .bind(expired)
            .fetch_one(&mut *tx)
            .await?;
        if !unchanged || owed {
            continue;
        }
        webhooks.extend(
            sqlx::query_scalar::<_, String>(
                "DELETE FROM webhook_deliveries WHERE transfer_id=? RETURNING webhook_id",
            )
            .bind(transfer)
            .fetch_all(&mut *tx)
            .await?,
        );
        for sql in [
            "DELETE FROM transfer_events WHERE transfer_id=?",
            "DELETE FROM transfers WHERE id=?",
        ] {
            sqlx::query(sql).bind(transfer).execute(&mut *tx).await?;
        }
        sqlx::query("UPDATE addresses SET open_transfers=open_transfers-1 WHERE id=?")
            .bind(row.get::<i64, _>("record_id"))
            .execute(&mut *tx)
            .await?;
        deleted += 1;
    }
    for webhook in webhooks {
        crate::delivery::queue::reschedule(&mut tx, &webhook).await?;
    }
    tx.commit().await?;
    Ok(deleted)
}

// The queries above spell the states out, as their partial indexes do.
const _: () = assert!(UNPAID == 0 && EXPIRED == 1);
