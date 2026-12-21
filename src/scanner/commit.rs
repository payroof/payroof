//! Atomic commit of observed blocks: transfers, movements, events, deliveries, confirmations,
//! holdings and the checkpoint.
use super::{
    events, holdings,
    parse::{Incoming, Outgoing},
};
use crate::{App, config::Chain, security::secret::id};
use num_bigint::BigUint;
use sqlx::Row;

/// A block of the window, fully observed but not yet committed.
pub(super) struct Observed {
    pub(super) height: i64,
    pub(super) hash: String,
    pub(super) parent: String,
    pub(super) incoming: Vec<Incoming>,
    /// Spending of watched addresses; applied to holdings once confirmed.
    pub(super) outgoing: Vec<Outgoing>,
}

/// Records consecutive observed blocks in one database transaction.
pub(super) async fn commit(app: &App, chain: &Chain, blocks: &[Observed]) -> anyhow::Result<()> {
    let mut tx = crate::db::write(&app.db).await?;
    for block in blocks {
        for item in &block.incoming {
            let owners = sqlx::query("SELECT id,project_id FROM receive_mappings WHERE address=?")
                .bind(&item.address)
                .fetch_all(&mut *tx)
                .await?;
            for owner in owners {
                // A row comes back only when the transfer was inserted or revived from
                // `orphaned`; re-observing a live transfer changes nothing, so `seen` is
                // emitted once per real transition.
                let changed: Option<String> = sqlx::query_scalar(
                    "INSERT INTO transfers
                     (id,project_id,mapping_id,chain,asset,address,sender,transaction_id,
                      event_index,amount,state,block_height,block_hash)
                     VALUES(?,?,?,?,?,?,?,?,?,?,'seen',?,?)
                     ON CONFLICT(project_id,chain,transaction_id,event_index,asset,address)
                     DO UPDATE SET state='seen',block_height=excluded.block_height,
                                   block_hash=excluded.block_hash
                     WHERE transfers.state='orphaned'
                     RETURNING id",
                )
                .bind(id("tr_")?)
                .bind(owner.get::<i64, _>("project_id"))
                .bind(owner.get::<i64, _>("id"))
                .bind(&chain.id)
                .bind(&item.asset)
                .bind(&item.address)
                .bind(&item.sender)
                .bind(&item.transaction)
                .bind(item.index)
                .bind(&item.amount)
                .bind(block.height)
                .bind(&block.hash)
                .fetch_optional(&mut *tx)
                .await?;
                if let Some(transfer) = changed {
                    events::record(&mut tx, &transfer, "seen").await?;
                }
            }
        }
        for item in &block.outgoing {
            let owners =
                sqlx::query_scalar::<_, i64>("SELECT id FROM receive_mappings WHERE address=?")
                    .bind(&item.address)
                    .fetch_all(&mut *tx)
                    .await?;
            for mapping in owners {
                sqlx::query(
                    "INSERT INTO movements
                     (chain,block_height,mapping_id,asset,transaction_id,event_index,amount)
                     VALUES(?,?,?,?,?,?,?) ON CONFLICT DO NOTHING",
                )
                .bind(&chain.id)
                .bind(block.height)
                .bind(mapping)
                .bind(&item.asset)
                .bind(&item.transaction)
                .bind(item.index)
                .bind(&item.amount)
                .execute(&mut *tx)
                .await?;
            }
        }
        sqlx::query("INSERT INTO chain_blocks(chain,height,hash,parent_hash) VALUES(?,?,?,?)")
            .bind(&chain.id)
            .bind(block.height)
            .bind(&block.hash)
            .bind(&block.parent)
            .execute(&mut *tx)
            .await?;
        confirm(&mut tx, chain, block.height).await?;
    }
    let newest = blocks.last().map_or(0, |b| b.height);
    sqlx::query("UPDATE chain_state SET next_height=?,healthy=1 WHERE chain=?")
        .bind(newest + 1)
        .bind(&chain.id)
        .execute(&mut *tx)
        .await?;
    let kept = super::KEPT_BLOCKS.max(i64::from(chain.confirmations));
    sqlx::query(
        "DELETE FROM chain_blocks WHERE rowid IN
         (SELECT rowid FROM chain_blocks WHERE chain=? AND height<? ORDER BY height LIMIT ?)",
    )
    .bind(&chain.id)
    .bind(newest + 1 - kept)
    .bind(super::PRUNE_BATCH)
    .execute(&mut *tx)
    .await?;
    // Applied movements are kept only as long as a reorg could still reach them.
    sqlx::query(
        "DELETE FROM movements WHERE id IN
         (SELECT id FROM movements WHERE chain=? AND block_height<? ORDER BY block_height LIMIT ?)",
    )
    .bind(&chain.id)
    .bind(newest + 1 - kept)
    .bind(super::PRUNE_BATCH)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Confirms the transfers that have enough blocks on top of them once `scanned` is committed, and
/// applies every movement of the same blocks to the holdings, in one pass of one transaction.
/// Finality is measured against the committed canonical scan height, never the unscanned RPC head.
async fn confirm(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    chain: &Chain,
    scanned: i64,
) -> anyhow::Result<()> {
    let final_height = scanned - i64::from(chain.confirmations) + 1;
    let mut confirmed = sqlx::query(
        "UPDATE transfers SET state='confirmed'
         WHERE chain=? AND state='seen' AND block_height<=?
         RETURNING id,mapping_id,block_height,asset,sender,amount",
    )
    .bind(&chain.id)
    .bind(final_height)
    .fetch_all(&mut **tx)
    .await?;
    // Deterministic order, so the confirmation sequence does not depend on row order.
    confirmed.sort_by_cached_key(|r| (r.get::<i64, _>("block_height"), r.get::<String, _>("id")));
    // Movements in the order they happened: by block, a block's credits before its debits (the
    // order inside a block is unknown, and this one never invents a shortfall).
    let mut movements = Vec::with_capacity(confirmed.len());
    for transfer in &confirmed {
        movements.push(holdings::Movement {
            height: transfer.get("block_height"),
            mapping: transfer.get("mapping_id"),
            asset: transfer.get("asset"),
            amount: parse_amount(transfer.get("amount"))?,
            credit: Some(transfer.get("sender")),
        });
    }
    let applied: i64 = sqlx::query_scalar("SELECT holdings_height FROM chain_state WHERE chain=?")
        .bind(&chain.id)
        .fetch_one(&mut **tx)
        .await?;
    if final_height > applied {
        let spent = sqlx::query(
            "SELECT block_height,mapping_id,asset,amount FROM movements
             WHERE chain=? AND block_height>? AND block_height<=? ORDER BY block_height,id",
        )
        .bind(&chain.id)
        .bind(applied)
        .bind(final_height)
        .fetch_all(&mut **tx)
        .await?;
        for movement in spent {
            movements.push(holdings::Movement {
                height: movement.get("block_height"),
                mapping: movement.get("mapping_id"),
                asset: movement.get("asset"),
                amount: parse_amount(movement.get("amount"))?,
                credit: None,
            });
        }
        sqlx::query("UPDATE chain_state SET holdings_height=? WHERE chain=?")
            .bind(final_height)
            .bind(&chain.id)
            .execute(&mut **tx)
            .await?;
    }
    // Stable: equal keys keep the order above.
    movements.sort_by_key(|m| (m.height, m.credit.is_none()));
    for movement in &movements {
        holdings::apply(tx, &chain.id, movement).await?;
    }
    for transfer in confirmed {
        // A reference gets its place in the confirmation order with its first confirmed payment.
        sqlx::query(
            "UPDATE receive_mappings SET confirmed_sequence=
               (SELECT COALESCE(MAX(confirmed_sequence),0)+1 FROM receive_mappings
                WHERE project_id=(SELECT project_id FROM receive_mappings WHERE id=?1)
                  AND confirmed_sequence IS NOT NULL)
             WHERE id=?1 AND confirmed_sequence IS NULL",
        )
        .bind(transfer.get::<i64, _>("mapping_id"))
        .execute(&mut **tx)
        .await?;
        events::record(tx, transfer.get("id"), "confirmed").await?;
    }
    Ok(())
}

fn parse_amount(amount: &str) -> anyhow::Result<BigUint> {
    BigUint::parse_bytes(amount.as_bytes(), 10)
        .ok_or_else(|| anyhow::anyhow!("stored amount is not a number"))
}
