//! Reorg handling: orphan unconfirmed transfers and step the checkpoint back.
use super::events;
use crate::{App, config::Chain};

/// Reverts to the block before the last scanned one when that block is no longer canonical.
/// Fails closed when a confirmed transfer would be affected.
pub(super) async fn rewind(app: &App, chain: &Chain, next: i64) -> anyhow::Result<()> {
    let confirmed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM transfers
         WHERE chain=? AND block_height>=? AND state='confirmed')",
    )
    .bind(&chain.id)
    .bind(next - 1)
    .fetch_one(&app.db)
    .await?;
    anyhow::ensure!(
        !confirmed,
        "reorg crosses confirmed transfer; operator review required"
    );
    // Movements applied to the holdings are as final as confirmed transfers.
    let applied: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM movements m
         WHERE m.chain=?1 AND m.block_height>=?2
           AND m.block_height<=(SELECT holdings_height FROM chain_state WHERE chain=?1))",
    )
    .bind(&chain.id)
    .bind(next - 1)
    .fetch_one(&app.db)
    .await?;
    anyhow::ensure!(
        !applied,
        "reorg crosses applied holdings movement; operator review required"
    );
    let mut tx = crate::db::write(&app.db).await?;
    let orphaned: Vec<String> = sqlx::query_scalar(
        "UPDATE transfers SET state='orphaned' WHERE chain=? AND block_height>=? AND state='seen'
         RETURNING id",
    )
    .bind(&chain.id)
    .bind(next - 1)
    .fetch_all(&mut *tx)
    .await?;
    for transfer in &orphaned {
        events::record(&mut tx, transfer, "orphaned").await?;
    }
    sqlx::query("DELETE FROM chain_blocks WHERE chain=? AND height>=?")
        .bind(&chain.id)
        .bind(next - 1)
        .execute(&mut *tx)
        .await?;
    // Nothing at or above the rewound height was applied, so unapplied movements are dropped
    // (the new chain's are recorded as it is scanned) and the applied height stays below it.
    sqlx::query("DELETE FROM movements WHERE chain=? AND block_height>=?")
        .bind(&chain.id)
        .bind(next - 1)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE chain_state SET next_height=?1,holdings_height=MIN(holdings_height,?1-1) WHERE chain=?2")
        .bind(next - 1)
        .bind(&chain.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
