//! Brings the database in line with the configuration before any worker or request runs.
use crate::config::Config;
use sqlx::{Row, SqlitePool};

/// Gives every configured chain its row, marks removed chains for a later backfill and refuses
/// settings that contradict stored data.
pub async fn prepare(db: &SqlitePool, config: &Config) -> anyhow::Result<()> {
    let mut tx = crate::db::write(db).await?;
    // Health is earned by this process's workers, never inherited from a previous run.
    sqlx::query("DELETE FROM worker_state")
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE chain_state SET healthy=0")
        .execute(&mut *tx)
        .await?;
    for chain in &config.chains {
        sqlx::query("INSERT INTO chain_state(chain) VALUES(?) ON CONFLICT DO NOTHING")
            .bind(&chain.id)
            .execute(&mut *tx)
            .await?;
    }
    for row in sqlx::query("SELECT id,chain FROM chain_state")
        .fetch_all(&mut *tx)
        .await?
    {
        let id: i64 = row.get("id");
        let name: String = row.get("chain");
        match config.chains.iter().find(|c| c.id == name) {
            // Removed: records made meanwhile are not watched there until it returns.
            None => {
                sqlx::query("UPDATE chain_state SET backfill_next=0,backfilled=0 WHERE id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            Some(chain) if chain.create2_factory.is_none() => {
                let used: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM create2_terms WHERE chain_id=?)",
                )
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
                anyhow::ensure!(
                    !used,
                    "chain {name} has create2 addresses: its create2_factory cannot be removed"
                );
                sqlx::query("UPDATE chain_state SET create2_factory=NULL WHERE id=?")
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
            Some(_) => {}
        }
    }
    for (id, project) in &config.projects {
        let source: Option<String> =
            sqlx::query_scalar("SELECT address_source FROM projects WHERE public_id=?")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let source =
            source.ok_or_else(|| anyhow::anyhow!("[projects.{id}]: unknown project id"))?;
        anyhow::ensure!(
            project.fee_bps.is_none() || source == "create2",
            "[projects.{id}]: fee_bps applies to create2 projects only"
        );
    }
    tx.commit().await?;
    Ok(())
}
