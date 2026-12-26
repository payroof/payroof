//! Reorg handling: orphan unconfirmed transfers and step the checkpoint back.
use super::events;
use crate::{App, config::Chain, time::now};

/// Reverts to the block before the last scanned one when that block is no longer canonical.
/// Fails closed when a confirmed transfer would be affected, or no older block hash is kept.
pub(super) async fn rewind(
    app: &App,
    chain: &Chain,
    chain_id: i64,
    next: i64,
) -> anyhow::Result<()> {
    let height = next - 1;
    let mut tx = crate::db::write(&app.db).await?;
    let anchored: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM chain_state WHERE id=?1 AND start_height>=?2)
             OR EXISTS(SELECT 1 FROM chain_blocks WHERE chain_id=?1 AND height=?2-1)",
    )
    .bind(chain_id)
    .bind(height)
    .fetch_one(&mut *tx)
    .await?;
    anyhow::ensure!(
        anchored,
        "chain {}: reorg reaches past the oldest kept block; operator review required",
        chain.id
    );
    let confirmed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM transfers
         WHERE chain_id=? AND state='confirmed' AND block_height>=?)",
    )
    .bind(chain_id)
    .bind(height)
    .fetch_one(&mut *tx)
    .await?;
    anyhow::ensure!(
        !confirmed,
        "reorg crosses confirmed transfer; operator review required"
    );
    let orphaned: Vec<String> = sqlx::query_scalar(
        "UPDATE transfers SET state='orphaned',orphaned_at=?
         WHERE chain_id=? AND state='seen' AND block_height>=? RETURNING id",
    )
    .bind(now())
    .bind(chain_id)
    .bind(height)
    .fetch_all(&mut *tx)
    .await?;
    for transfer in &orphaned {
        events::record(&mut tx, transfer, "orphaned").await?;
    }
    sqlx::query("DELETE FROM chain_blocks WHERE chain_id=? AND height>=?")
        .bind(chain_id)
        .bind(height)
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE chain_state SET next_height=? WHERE id=?")
        .bind(height)
        .bind(chain_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}
