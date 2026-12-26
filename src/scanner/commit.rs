//! Atomic commit of observed blocks: transfers, events, deliveries, confirmations and the
//! checkpoint.
use super::{events, parse::Incoming};
use crate::{
    App,
    config::{Amount, Chain},
    crypto::hex,
    records::{self, Keys, Project},
    security::secret::id,
};
use sqlx::{Row, SqliteConnection};
use std::collections::HashMap;
use std::collections::hash_map::Entry;

/// A block of the window, fully observed but not yet committed.
pub(super) struct Observed {
    pub(super) height: i64,
    pub(super) hash: String,
    pub(super) parent: String,
    pub(super) time: i64,
    pub(super) incoming: Vec<Incoming>,
}

/// The transfer row of exactly this payment.
const SAME_PAYMENT: &str = "SELECT id,state FROM transfers
     WHERE project_id=? AND chain_id=? AND transaction_id=? AND event_index=? AND asset=?
       AND address=?";
/// An orphaned transfer mined again with another log index.
const MOVED_PAYMENT: &str = "SELECT id FROM transfers
     WHERE project_id=? AND chain_id=? AND transaction_id=? AND asset=? AND address=?
       AND sender=? AND amount=? AND state='orphaned' ORDER BY event_index LIMIT 1";

/// The record watched at an address that really is its address on this chain.
struct Owner {
    record: i64,
    project: i64,
}

async fn owner(
    db: &mut SqliteConnection,
    projects: &mut HashMap<i64, Project>,
    chain_id: i64,
    address: &str,
) -> anyhow::Result<Option<Owner>> {
    let Some(bytes) = hex::address(address) else {
        return Ok(None);
    };
    let Some(row) = sqlx::query(
        "SELECT a.id,a.project_id,a.address_index,p.address_source FROM watched w
         JOIN addresses a ON a.id=w.record_id
         JOIN projects p ON p.id=a.project_id WHERE w.address=?",
    )
    .bind(&bytes[..])
    .fetch_optional(&mut *db)
    .await?
    else {
        return Ok(None);
    };
    let owner = Owner {
        record: row.get("id"),
        project: row.get("project_id"),
    };
    // Deposit addresses differ between chains: one that belongs to another chain is not ours here.
    if row.get::<&str, _>("address_source") == "create2" {
        if let Entry::Vacant(entry) = projects.entry(owner.project) {
            entry.insert(Project::load(db, owner.project).await?);
        }
        let project = &projects[&owner.project];
        debug_assert!(matches!(project.keys, Keys::Create2 { .. }));
        let index = u32::try_from(row.get::<i64, _>("address_index"))?;
        if project.address(chain_id, index)? != Some(bytes) {
            return Ok(None);
        }
    }
    Ok(Some(owner))
}

/// Inserts a payment or revives it from `orphaned`; re-observing a live transfer changes nothing,
/// so `seen` is emitted once per real transition.
async fn observe(
    db: &mut SqliteConnection,
    chain_id: i64,
    owner: &Owner,
    block: &Observed,
    item: &Incoming,
) -> anyhow::Result<()> {
    let same = sqlx::query(SAME_PAYMENT)
        .bind(owner.project)
        .bind(chain_id)
        .bind(&item.transaction)
        .bind(item.index)
        .bind(&item.asset)
        .bind(&item.address)
        .fetch_optional(&mut *db)
        .await?;
    let orphan: Option<String> = match same {
        Some(row) if row.get::<&str, _>("state") == "orphaned" => Some(row.get("id")),
        Some(_) => return Ok(()),
        None => {
            sqlx::query_scalar(MOVED_PAYMENT)
                .bind(owner.project)
                .bind(chain_id)
                .bind(&item.transaction)
                .bind(&item.asset)
                .bind(&item.address)
                .bind(&item.sender)
                .bind(&item.amount)
                .fetch_optional(&mut *db)
                .await?
        }
    };
    let transfer = if let Some(transfer) = orphan {
        sqlx::query(
            "UPDATE transfers SET state='seen',orphaned_at=NULL,event_index=?,sender=?,amount=?,
                    block_height=?,block_hash=?,block_time=? WHERE id=?",
        )
        .bind(item.index)
        .bind(&item.sender)
        .bind(&item.amount)
        .bind(block.height)
        .bind(&block.hash)
        .bind(block.time)
        .bind(&transfer)
        .execute(&mut *db)
        .await?;
        transfer
    } else {
        let transfer = id("tr_")?;
        sqlx::query(
            "INSERT INTO transfers
             (id,project_id,record_id,chain_id,asset,address,sender,transaction_id,event_index,
              amount,state,block_height,block_hash,block_time)
             VALUES(?,?,?,?,?,?,?,?,?,?,'seen',?,?,?)",
        )
        .bind(&transfer)
        .bind(owner.project)
        .bind(owner.record)
        .bind(chain_id)
        .bind(&item.asset)
        .bind(&item.address)
        .bind(&item.sender)
        .bind(&item.transaction)
        .bind(item.index)
        .bind(&item.amount)
        .bind(block.height)
        .bind(&block.hash)
        .bind(block.time)
        .execute(&mut *db)
        .await?;
        sqlx::query("UPDATE addresses SET open_transfers=open_transfers+1 WHERE id=?")
            .bind(owner.record)
            .execute(&mut *db)
            .await?;
        transfer
    };
    events::record(db, &transfer, "seen").await
}

/// Records consecutive observed blocks in one database transaction.
pub(super) async fn commit(
    app: &App,
    chain: &Chain,
    chain_id: i64,
    blocks: &[Observed],
) -> anyhow::Result<()> {
    let Some(newest) = blocks.last().map(|b| b.height) else {
        return Ok(());
    };
    let mut tx = crate::db::write(&app.db).await?;
    let mut projects = HashMap::new();
    for block in blocks {
        for item in &block.incoming {
            if let Some(owner) = owner(&mut tx, &mut projects, chain_id, &item.address).await? {
                observe(&mut tx, chain_id, &owner, block, item).await?;
            }
        }
        sqlx::query(
            "INSERT INTO chain_blocks(chain_id,height,hash,parent_hash,time) VALUES(?,?,?,?,?)",
        )
        .bind(chain_id)
        .bind(block.height)
        .bind(&block.hash)
        .bind(&block.parent)
        .bind(block.time)
        .execute(&mut *tx)
        .await?;
        confirm(&mut tx, chain, chain_id, block.height).await?;
    }
    sqlx::query("UPDATE chain_state SET next_height=?,healthy=1 WHERE id=?")
        .bind(newest + 1)
        .bind(chain_id)
        .execute(&mut *tx)
        .await?;
    // The time of the newest final block: what every earlier payment is settled by. Only grows.
    sqlx::query(
        "UPDATE chain_state SET final_height=b.height,
                final_time=MAX(COALESCE(final_time,0),b.time)
         FROM (SELECT height,time FROM chain_blocks WHERE chain_id=?1 AND height=?2) AS b
         WHERE id=?1 AND COALESCE(final_height,-1)<b.height",
    )
    .bind(chain_id)
    .bind(newest - i64::from(chain.confirmations) + 1)
    .execute(&mut *tx)
    .await?;
    sqlx::query(super::PRUNE_BLOCKS)
        .bind(chain_id)
        .bind(newest + 1 - super::kept_blocks(chain))
        .bind(super::PRUNE_BATCH)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Confirms the transfers that have enough blocks on top of them once `scanned` is committed.
/// Finality is measured against the committed canonical scan height, never the unscanned RPC head.
async fn confirm(
    db: &mut SqliteConnection,
    chain: &Chain,
    chain_id: i64,
    scanned: i64,
) -> anyhow::Result<()> {
    let mut confirmed = sqlx::query(
        "UPDATE transfers SET state='confirmed'
         WHERE chain_id=? AND state='seen' AND block_height<=?
         RETURNING rowid,id,record_id,block_height,asset,amount",
    )
    .bind(chain_id)
    .bind(scanned - i64::from(chain.confirmations) + 1)
    .fetch_all(&mut *db)
    .await?;
    // The address feed is in the order things happened: by block, then as observed.
    confirmed.sort_by_key(|r| (r.get::<i64, _>("block_height"), r.get::<i64, _>("rowid")));
    for transfer in confirmed {
        let amount = Amount::parse(transfer.get("amount"))
            .ok_or_else(|| anyhow::anyhow!("stored amount is not a number"))?;
        let retained = chain
            .asset(transfer.get("asset"))
            .is_some_and(|a| amount.value() >= a.retain_minimum.value());
        if retained {
            records::keep(db, transfer.get("record_id"), chain_id).await?;
        }
        events::record(db, transfer.get("id"), "confirmed").await?;
    }
    Ok(())
}
